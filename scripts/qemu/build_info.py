"""Validate kernel build features and kernel files in the two boot media."""
import argparse
from pathlib import Path
import struct
import sys


def features(elf):
    if elf[:6] != b"\x7fELF\x02\x01":
        raise ValueError("expected little-endian ELF64")
    table, = struct.unpack_from("<Q", elf, 40)
    stride, count, names = struct.unpack_from("<HHH", elf, 58)
    if stride != 64 or not 0 < names < count or table + stride * count > len(elf):
        raise ValueError("invalid ELF section table")

    def contents(i):
        offset, size = struct.unpack_from("<QQ", elf, table + stride * i + 24)
        if offset + size > len(elf):
            raise ValueError("truncated ELF section")
        return elf[offset:offset + size]

    strings = contents(names)
    matches = []
    for i in range(count):
        name, = struct.unpack_from("<I", elf, table + stride * i)
        if strings.startswith(b".snakeos.build\0", name):
            matches.append(i)
    if len(matches) != 1:
        raise ValueError("expected one .snakeos.build section")
    magic, version, flags, reserved = struct.unpack("<8sBBH", contents(matches[0]))
    if magic != b"SNAKEOS\0" or version != 1 or reserved or flags & ~15:
        raise ValueError("unknown kernel metadata")
    return flags


def iso_kernel(image):
    return iso_file(image, b"KERNEL.ELF;1")


def iso_file(image, name):
    root, size = struct.unpack_from("<I4xI", image, 16 * 2048 + 158)
    pos = root * 2048
    end = min(len(image), pos + size)
    while pos < end:
        n = image[pos]
        if not n:
            pos = (pos // 2048 + 1) * 2048
            continue
        if image[pos + 33:pos + 33 + image[pos + 32]] == name:
            lba, length = struct.unpack_from("<I4xI", image, pos + 2)
            return image[lba * 2048:lba * 2048 + length]
        pos += n
    raise ValueError(f"{name!r} missing from ISO")


def disk_kernel(image):
    start = struct.unpack_from("<I", image, 446 + 8)[0] * 512
    sector, spc, reserved, copies, entries, _, _, fat_size = struct.unpack_from(
        "<HBHBHHBH", image, start + 11)
    if sector != 512 or not spc or not fat_size:
        raise ValueError("expected a FAT16 boot disk")
    fat = start + sector * reserved
    root = fat + sector * copies * fat_size
    data = root + ((entries * 32 + 511) // 512) * sector
    for pos in range(root, root + entries * 32, 32):
        if image[pos:pos + 11] != b"KERNEL  ELF":
            continue
        cluster, length = struct.unpack_from("<HI", image, pos + 26)
        buf = bytearray()
        seen = set()
        while len(buf) < length:
            if cluster in seen or not 2 <= cluster < 0xfff8:
                raise ValueError("invalid FAT16 chain")
            seen.add(cluster)
            offset = data + (cluster - 2) * spc * sector
            buf.extend(image[offset:offset + spc * sector])
            cluster, = struct.unpack_from("<H", image, fat + 2 * cluster)
        return buf[:length]
    raise ValueError("KERNEL.ELF missing from FAT16")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kernel", type=Path)
    parser.add_argument("--images", type=Path, help="also verify staged, ISO and FAT16 kernels")
    args = parser.parse_args()
    try:
        kernel = args.kernel.read_bytes()
        if features(kernel) != 3:
            raise ValueError("expected selftest + disk-write")
        if args.images:
            for name, extract in [("esp/kernel.elf", bytes), ("SnakeOS.iso", iso_kernel),
                                  ("esp.img", disk_kernel)]:
                if extract((args.images / name).read_bytes()) != kernel:
                    raise ValueError(f"wrong kernel in {name}")
    except (ValueError, IndexError, OSError, struct.error) as error:
        sys.exit(f"kernel check failed: {error}")


if __name__ == "__main__":
    main()
