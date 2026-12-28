#!/usr/bin/env python3
"""Create raw data-disk images with an MBR or GPT partition table (stage 6c/6d).

Used by ``scripts/run-qemu.py`` for the default NVMe and SATA test disks so
the kernel's partition and FAT32 layers have real disks to detect:

* ``ensure_disk(path, "gpt")``  protective MBR + GPT header at LBA 1 +
  128-entry table at LBA 2 (one basic-data partition named ``SNAKEOS``,
  LBA 2048..total-34) + backup table/header at the end of the disk;
* ``ensure_disk(path, "mbr")``  MBR at LBA 0 with one bootable partition of
  type 0x0C (FAT32 LBA) starting at LBA 2048 and running to the end.

The data partition is formatted as a FAT32 volume (tools/mkfat.py) holding
``HELLO.TXT``, ``DOCS/README.TXT`` and the stage 7 user-program fixture
``BIN/HELLO.ELF`` (from tools/mkuser.py) so the kernel's stage 6d disk
self-test can mount, read, create and unlink files. An existing image whose data
partition already carries a FAT32 boot sector is left untouched so files
written by the guest persist across boots; an image with a partition table
but an unformatted partition (e.g. created by an earlier stage) gets the
partition table rewritten and the FAT32 volume added. Custom paths passed via
``--nvme-disk PATH`` / ``--sata-disk PATH`` are not formatted here.

Both layouts are deterministic (fixed GUIDs). Standard library only.
"""
import argparse
import os
import struct
import sys
import zlib

import mkfat

SECTOR = 512
DEFAULT_SIZE = 16 * 1024 * 1024
PART_START = 2048

MBR_FAT32_LBA = 0x0C
MBR_GPT_PROTECTIVE = 0xEE

# GPT "basic data" partition type GUID EBD0A0A2-B9E5-4433-87C0-68B6B72699C7
# in on-disk mixed-endian layout.
GPT_BASIC_DATA = bytes([
    0xA2, 0xD0, 0xA0, 0xEB, 0xE5, 0xB9, 0x33, 0x44,
    0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7,
])
DISK_GUID = bytes([
    0x53, 0x4E, 0x41, 0x4B, 0x45, 0x4F, 0x53, 0x2D,
    0x44, 0x49, 0x53, 0x4B, 0x00, 0x00, 0x00, 0x01,
])
PART_GUID = bytes([
    0x53, 0x4E, 0x41, 0x4B, 0x45, 0x4F, 0x53, 0x2D,
    0x50, 0x41, 0x52, 0x54, 0x00, 0x00, 0x00, 0x01,
])
GPT_ENTRIES = 128
GPT_ENTRY_SIZE = 128
GPT_TABLE_SECTORS = GPT_ENTRIES * GPT_ENTRY_SIZE // SECTOR  # 32


def _crc32(data: bytes) -> int:
    return zlib.crc32(data) & 0xFFFFFFFF


def _write_at(path: str, offset: int, data: bytes) -> None:
    with open(path, "r+b") as f:
        f.seek(offset)
        f.write(data)


def _create_zero(path: str, size: int) -> None:
    parent = os.path.dirname(os.path.abspath(path))
    os.makedirs(parent, exist_ok=True)
    with open(path, "wb") as f:
        f.truncate(size)


def _mbr_entry(status: int, ptype: int, start: int, count: int) -> bytes:
    e = bytearray(16)
    e[0] = status
    e[1:4] = b"\x00\x02\x00"      # CHS start (unused, LBA only)
    e[4] = ptype
    e[5:8] = b"\xFE\xFF\xFF"      # CHS end (unused)
    struct.pack_into("<I", e, 8, start)
    struct.pack_into("<I", e, 12, count)
    return bytes(e)


def _mbr_sector(entry: bytes) -> bytes:
    mbr = bytearray(SECTOR)
    mbr[446:462] = entry
    mbr[510:512] = b"\x55\xAA"
    return bytes(mbr)


def format_mbr(path: str, size: int = DEFAULT_SIZE) -> dict:
    """Write an MBR with one bootable 0x0C (FAT32 LBA) partition."""
    total = size // SECTOR
    if total <= PART_START:
        raise ValueError("disk too small for an MBR partition at LBA 2048")
    count = total - PART_START
    _write_at(path, 0, _mbr_sector(_mbr_entry(0x80, MBR_FAT32_LBA, PART_START, count)))
    return {
        "scheme": "mbr",
        "type": "fat32",
        "start": PART_START,
        "blocks": count,
        "name": "",
    }


def _gpt_header(current: int, backup: int, first_usable: int, last_usable: int,
                entry_lba: int, entries_crc: int) -> bytes:
    hdr = bytearray(SECTOR)
    hdr[0:8] = b"EFI PART"
    struct.pack_into("<I", hdr, 8, 0x00010000)       # revision 1.0
    struct.pack_into("<I", hdr, 12, 92)              # header size
    struct.pack_into("<Q", hdr, 24, current)
    struct.pack_into("<Q", hdr, 32, backup)
    struct.pack_into("<Q", hdr, 40, first_usable)
    struct.pack_into("<Q", hdr, 48, last_usable)
    hdr[56:72] = DISK_GUID
    struct.pack_into("<Q", hdr, 72, entry_lba)
    struct.pack_into("<I", hdr, 80, GPT_ENTRIES)
    struct.pack_into("<I", hdr, 84, GPT_ENTRY_SIZE)
    struct.pack_into("<I", hdr, 88, entries_crc)
    struct.pack_into("<I", hdr, 16, _crc32(bytes(hdr[:92])))
    return bytes(hdr)


def format_gpt(path: str, size: int = DEFAULT_SIZE, name: str = "SNAKEOS") -> dict:
    """Write protective MBR + primary/backup GPT with one basic-data partition."""
    total = size // SECTOR
    first_usable = 34
    last_usable = total - 34
    if last_usable <= PART_START:
        raise ValueError("disk too small for a GPT partition at LBA 2048")
    first = PART_START
    last = last_usable

    entries = bytearray(GPT_ENTRIES * GPT_ENTRY_SIZE)
    e = entries[0:GPT_ENTRY_SIZE]
    e[0:16] = GPT_BASIC_DATA
    e[16:32] = PART_GUID
    struct.pack_into("<Q", e, 32, first)
    struct.pack_into("<Q", e, 40, last)
    raw_name = name.encode("utf-16-le")
    if len(raw_name) > 72:
        raise ValueError("partition name too long")
    e[56:56 + len(raw_name)] = raw_name
    entries[0:GPT_ENTRY_SIZE] = e
    entries = bytes(entries)
    entries_crc = _crc32(entries)

    backup_entry_lba = total - 1 - GPT_TABLE_SECTORS  # total - 33
    primary_hdr = _gpt_header(1, total - 1, first_usable, last_usable, 2, entries_crc)
    backup_hdr = _gpt_header(total - 1, 1, first_usable, last_usable,
                             backup_entry_lba, entries_crc)

    protective = _mbr_sector(_mbr_entry(0x00, MBR_GPT_PROTECTIVE, 1, total - 1))
    _write_at(path, 0, protective)
    _write_at(path, 1 * SECTOR, primary_hdr)
    _write_at(path, 2 * SECTOR, entries)
    _write_at(path, backup_entry_lba * SECTOR, entries)
    _write_at(path, (total - 1) * SECTOR, backup_hdr)
    return {
        "scheme": "gpt",
        "type": "basic-data",
        "start": first,
        "blocks": last - first + 1,
        "name": name,
    }


def has_mbr_signature(path: str) -> bool:
    try:
        with open(path, "rb") as f:
            head = f.read(SECTOR)
    except OSError:
        return False
    return len(head) == SECTOR and head[510:512] == b"\x55\xAA"


def _partition_has_fat32(path: str, start: int) -> bool:
    """True when the partition at LBA `start` already holds a FAT32 volume."""
    try:
        with open(path, "rb") as f:
            f.seek(start * SECTOR)
            bs = f.read(SECTOR)
    except OSError:
        return False
    if len(bs) != SECTOR or bs[510:512] != b"\x55\xAA":
        return False
    bytes_per_sector = struct.unpack_from("<H", bs, 0x0B)[0]
    fat32_sectors = struct.unpack_from("<I", bs, 0x24)[0]
    return bytes_per_sector == SECTOR and fat32_sectors != 0


def format_data_volume(path: str, start: int, count: int, *, bin_files=None) -> int:
    """Write the FAT32 test fixture into the partition [start, start+count)."""
    vol, clusters = mkfat.build_fat32_volume_bytes(count, mkfat.FAT32_SPC, start, bin_files=bin_files)
    _write_at(path, start * SECTOR, vol)
    return clusters


def create_program_disk(path: str, scheme: str, elf: bytes, *, init: bool = False,
                        exec_target: bytes | None = None, app: bytes | None = None,
                        tools: dict[str, bytes] | None = None) -> None:
    """Create a new, disposable FAT32 fixture. Never reuse an existing disk."""
    partition = {"gpt": format_gpt, "mbr": format_mbr}[scheme]
    bin_files = {"INIT.ELF" if init else "HELLO.ELF": elf}
    if app is not None:
        bin_files["MYAPP.ELF"] = app
    if tools:
        bin_files.update(tools)
    if exec_target is not None:
        if init or exec_target == elf:
            raise ValueError("exec smoke test requires two distinct programs")
        bin_files.update({"INIT.ELF": exec_target, "TXT.ELF": b"not an ELF image\n"})
    size = DEFAULT_SIZE
    while sum(map(len, bin_files.values())) + 2 * 1024 * 1024 > size:
        size += DEFAULT_SIZE
    with open(path, "xb") as image:
        image.truncate(size)
    info = partition(path, size)
    format_data_volume(path, info["start"], info["blocks"], bin_files=bin_files)


def ensure_disk(path: str, scheme: str, size: int = DEFAULT_SIZE) -> str:
    """Make sure `path` holds a `scheme` ("mbr"/"gpt") disk with FAT32 data.

    Returns "created" (new file, formatted), "formatted" (existing image
    without a usable FAT32 volume, formatted in place) or "kept" (already
    has a partition table and FAT32 volume, left untouched).
    """
    if scheme not in ("mbr", "gpt"):
        raise ValueError(f"unknown partition scheme: {scheme}")
    if not os.path.exists(path):
        _create_zero(path, size)
        action = "created"
    elif os.path.getsize(path) != size:
        _create_zero(path, size)
        action = "formatted"
    elif not has_mbr_signature(path):
        action = "formatted"
    elif _partition_has_fat32(path, PART_START):
        return "kept"
    else:
        action = "formatted"
    info = format_mbr(path, size) if scheme == "mbr" else format_gpt(path, size)
    format_data_volume(path, info["start"], info["blocks"])
    return action


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Create/rewrite the partition table of a raw data-disk image (MBR "
            "FAT32-LBA or protective MBR + GPT) without formatting its FAT32 "
            "data volume. Note: unlike ensure_disk(), the CLI rewrites the "
            "partition table unconditionally. Prefer scripts/run-qemu.py for "
            "test disks, which formats missing FAT32 volumes automatically."
        ),
    )
    parser.add_argument("image", metavar="image", help="raw disk image path (created zero-filled with size_bytes if missing)")
    parser.add_argument("scheme", choices=("mbr", "gpt"), help="partition table scheme")
    parser.add_argument(
        "size_bytes",
        nargs="?",
        type=int,
        default=DEFAULT_SIZE,
        metavar="size_bytes",
        help=f"image size in bytes used when creating a missing image (default: {DEFAULT_SIZE})",
    )
    args = parser.parse_args(argv)
    if not os.path.exists(args.image):
        _create_zero(args.image, args.size_bytes)
    info = format_mbr(args.image, args.size_bytes) if args.scheme == "mbr" else format_gpt(args.image, args.size_bytes)
    print(f"mkdisk: {args.image} {info}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
