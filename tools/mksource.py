"""Build a fresh SnakeOS /src volume. Never follow links or overwrite an image."""
import argparse
import os
from pathlib import Path
import stat
import struct
import tarfile
import zlib

SECTOR = 512
ENTRY = struct.Struct("<HHIQQ")
HEADER = struct.Struct("<8sQQQQII")
MAGIC = b"SNAKESRC"
ROOT_MAGIC = b"SNAKERO1"


def paths(root):
    for base, dirs, files in os.walk(root, onerror=fail):
        for name in dirs + files:
            path = Path(base, name)
            yield ("/" + path.relative_to(root).as_posix()).encode(), path


def fail(error):
    raise error


def tar_entries(archive, strip_root):
    # Preserve exact bytes, case distinctions, modes and link targets on Windows.
    prefix = None
    for member in archive:
        name = member.name.removeprefix("./")
        if strip_root:
            top, _, name = name.partition("/")
            if prefix is None:
                prefix = top
            if top != prefix or (not name and not member.isdir()):
                raise ValueError("expected a single top-level directory")
        if not name and member.isdir():
            continue
        if member.islnk():
            target = member.linkname.removeprefix("./")
            if strip_root:
                top, _, target = target.partition("/")
                if top != prefix:
                    raise ValueError("hard link outside source root")
            member.linkname = target
        elif not (member.isfile() or member.isdir() or member.issym()):
            raise ValueError(f"unsupported archive entry: {name}")
        yield ("/" + name).encode(), member


def build(root, image, journal_mib=64, strip_root=False):
    if root.is_file():
        with tarfile.open(root, "r:") as archive:
            pack(sorted(tar_entries(archive, strip_root), key=lambda x: x[0]),
                 image, journal_mib, archive=archive)
        return
    if strip_root:
        raise ValueError("--strip-root is for uncompressed tar input")

    root = root.resolve(strict=True)
    if not root.is_dir() or root in image.resolve().parents or journal_mib <= 0:
        raise ValueError("use a directory and a new image outside it, with a positive journal size")
    pack(sorted(paths(root)), image, journal_mib, root=root)


def pack(entries, image, journal_mib, root=None, archive=None, magic=MAGIC):
    if journal_mib <= 0:
        raise ValueError("expected a positive journal size")
    dirs, names = {b""}, set()
    for name, _ in entries:
        if (name in names or any(p in (b"", b".", b"..") for p in name[1:].split(b"/"))
                or b"\0" in name):
            raise ValueError(f"invalid path: {name!r}")
        names.add(name)
    del names

    if len(entries) > 300_000:
        raise ValueError("too many entries")
    index = bytearray()
    seen = {}
    with image.open("xb+") as out:
        out.write(bytes(SECTOR))
        for i, (name, path) in enumerate(entries):
            if len(name) > (1024 if magic == ROOT_MAGIC else 1020) or any(len(s) > 255 for s in name.split(b"/")):
                raise ValueError(f"path exceeds ABI limit: {path}")
            name.decode()
            if name.rpartition(b"/")[0] not in dirs:
                raise ValueError(f"missing parent directory for {name!r}")
            if archive:
                mode = path.mode | (stat.S_IFDIR if path.isdir() else
                                    stat.S_IFLNK if path.issym() else stat.S_IFREG)
                key = ("/" + path.linkname).encode() if path.islnk() else name
            else:
                info = path.lstat()
                mode = info.st_mode
                key = info.st_dev, info.st_ino
            lba = size = 0
            if stat.S_ISDIR(mode):
                kind = 1
                dirs.add(name)
            elif archive and path.islnk():
                if key not in seen:
                    raise ValueError(f"hard link needs an earlier regular target: {path.name}")
                kind, lba = 2, seen[key]
            elif not archive and stat.S_ISREG(mode) and info.st_nlink > 1 and key in seen:
                kind, lba = 2, seen[key]
            else:
                if stat.S_ISLNK(mode):
                    kind = 3
                    data = path.linkname.encode() if archive else os.readlink(path).encode()
                elif stat.S_ISREG(mode):
                    kind = 0
                    if archive or info.st_nlink > 1:
                        seen[key] = i
                    data = archive.extractfile(path).read() if archive else path.read_bytes()
                else:
                    raise ValueError(f"unsupported file: {path}")
                lba, size = out.tell() // SECTOR, len(data)
                out.write(data)
                out.write(bytes(-size % SECTOR))
            index.extend(ENTRY.pack(kind, len(name), mode, lba, size))
            index.extend(name)
        if len(index) > 32 << 20:
            raise ValueError("source index exceeds 32 MiB")
        start = out.tell() // SECTOR
        out.write(index)
        out.write(bytes(-len(index) % SECTOR))
        journal = out.tell() // SECTOR
        end = journal + journal_mib * 2048
        out.truncate(end * SECTOR)
        # Read back every entry, including empty directories, before publishing.
        pos = 0
        for i, (name, path) in enumerate(entries):
            kind, n, mode, block, size = ENTRY.unpack_from(index, pos)
            pos += ENTRY.size
            if index[pos:pos+n] != name or (not archive and path.lstat().st_mode != mode):
                raise ValueError(f"metadata changed: {path}")
            pos += n
            if kind == 2:
                if not archive and not path.samefile(entries[block][1]):
                    raise ValueError(f"link changed: {path}")
            elif kind != 1:
                out.seek(block * SECTOR)
                if archive:
                    expected = path.linkname.encode() if kind == 3 else archive.extractfile(path).read()
                else:
                    expected = os.readlink(path).encode() if kind == 3 else path.read_bytes()
                if out.read(size) != expected:
                    raise ValueError(f"data changed: {path}")
        out.seek(start * SECTOR)
        if out.read(len(index)) != index or (not archive and sorted(paths(root)) != entries):
            raise ValueError("index mismatch or source changed")
        header = HEADER.pack(magic, start, len(index), journal, end, len(entries), zlib.crc32(index))
        out.seek(0)
        out.write(header + struct.pack("<I", zlib.crc32(header)))
    print(f"{len(entries)} entries verified, {end * SECTOR} bytes, {journal_mib} MiB journal")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("image", type=Path)
    parser.add_argument("--journal-mib", type=int, default=64)
    parser.add_argument("--strip-root", action="store_true", help="omit the common tar parent directory")
    args = parser.parse_args()
    build(args.root, args.image, args.journal_mib, args.strip_root)
