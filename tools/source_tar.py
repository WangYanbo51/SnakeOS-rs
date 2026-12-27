"""Export a stopped SnakeOS source or root image, including committed edits, to a new tar."""
import argparse
from dataclasses import dataclass
from io import BytesIO
from pathlib import Path
import struct
import tarfile
import zlib

from mksource import ENTRY, HEADER, MAGIC, ROOT_MAGIC, SECTOR


def check(condition):
    if not condition:
        raise ValueError("invalid source image or journal")


def name(raw):
    check(raw.startswith(b"/") and len(raw) <= 1024 and b"\0" not in raw)
    check(all(part not in (b"", b".", b"..") and len(part) <= 255 for part in raw[1:].split(b"/")))
    return raw[1:].decode()


@dataclass(eq=False)
class Node:
    kind: int
    mode: int
    start: int = 0
    size: int = 0
    data: bytearray | None = None

    def read(self, disk):
        if self.data is not None:
            return self.data
        disk.seek(self.start * SECTOR)
        data = disk.read(self.size)
        check(len(data) == self.size)
        return data


def tree(disk):
    h = disk.read(SECTOR)
    magic, start, size, journal, end, count, crc = HEADER.unpack_from(h)
    check(magic in (MAGIC, ROOT_MAGIC) and zlib.crc32(h[:48]) == int.from_bytes(h[48:52], "little"))
    check(0 < start <= journal < end and start + (size + 511) // 512 == journal)
    check(size <= 32 << 20 and count <= 300_000 and (end - journal) % 8 == 0)
    check(disk.seek(0, 2) == end * SECTOR)
    disk.seek(start * SECTOR)
    index = disk.read(size)
    check(zlib.crc32(index) == crc)
    nodes, entries, pos = [], {}, 0
    for i in range(count):
        kind, n, mode, block, length = ENTRY.unpack_from(index, pos)
        pos += ENTRY.size
        path = name(index[pos:pos+n])
        pos += n
        check(path not in entries and kind in (0, 1, 2, 3))
        if kind == 2:
            check(block < i and nodes[block].kind == 0)
            node = nodes[block]
        else:
            if kind != 1:
                check(0 < block <= start and length <= (start - block) * SECTOR)
            node = Node(kind, mode, block, length)
        entries[path] = node
        nodes.append(node)
    check(pos == size)
    del nodes
    for sector in range(journal, end, 8):
        disk.seek(sector * SECTOR)
        b = disk.read(4096)
        if not any(b[:SECTOR]):
            break
        marker, checksum, addr, op, n, m, offset = struct.unpack_from("<4sIQBxHH2xQ", b)
        check(marker == b"EDIT" and addr == sector and zlib.crc32(b[8:]) == checksum)
        check(32 + n + m <= len(b) and m <= 2048)
        path = name(b[32:32+n])
        payload = b[32+n:32+n+m]
        if op in (1, 2):
            check(path not in entries)
            entries[path] = Node(op - 1, 0o644 if op == 1 else 0o755)
            continue
        node = entries[path]
        check(node.kind != 1)
        if op == 3:
            node.kind, node.data = 0, bytearray()
        elif op == 4:
            del entries[path]
        elif op in (5, 6):
            dst = name(payload)
            check(op == 6 or dst not in entries)
            check(dst not in entries or entries[dst].kind != 1)
            if entries.get(dst) is not node:
                entries[dst] = node
                if op == 6:
                    del entries[path]
        elif op == 7:
            check(max(node.size if node.data is None else 0, offset + m) <= 16 << 20)
            if node.data is None:
                node.data = bytearray(node.read(disk))
            node.kind = 0
            if len(node.data) < offset:
                node.data.extend(bytes(offset - len(node.data)))
            node.data[offset:offset+m] = payload
        else:
            raise ValueError("unknown source edit")
    return entries


def export(image, output):
    with image.open("rb") as disk:
        entries = tree(disk)
        seen = {}
        with tarfile.open(output, "x") as archive:
            for path, node in sorted(entries.items()):
                info = tarfile.TarInfo(path)
                info.mode = node.mode & 0o777
                stream = None
                if node.kind == 1:
                    info.type = tarfile.DIRTYPE
                elif node.kind == 3:
                    info.type = tarfile.SYMTYPE
                    info.linkname = node.read(disk).decode()
                elif node in seen:
                    info.type = tarfile.LNKTYPE
                    info.linkname = seen[node]
                else:
                    seen[node] = path
                    data = node.read(disk)
                    info.size = len(data)
                    stream = BytesIO(data)
                archive.addfile(info, stream)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("image", type=Path)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    export(args.image, args.output)
