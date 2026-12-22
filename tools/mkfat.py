#!/usr/bin/env python3
"""Build bootable FAT12/FAT16 images from a staging directory (no external tools).

Two entry points:

* ``build(stage, out_path)``        whole-disk image: MBR + 64 MiB FAT16 volume
                                    (what QEMU exposes as a virtio disk)
* ``build_volume(stage, out_path)`` bare FAT volume without an MBR
                                    (used as the El Torito EFI boot image
                                    embedded in the ISO by tools/mkiso.py;
                                    defaults to a 1.44 MiB FAT12 "floppy")

The FAT type (12 or 16) is chosen from the cluster count, as the spec
requires. Only 8.3 names are supported (UPPERCASE); that is deliberate: the
ESP layout is fixed and small (EFI/BOOT/BOOTX64.EFI on the ISO ESP image,
which excludes KERNEL.ELF; disk images also carry KERNEL.ELF).

Usage: mkfat.py <staging_dir> <out.img>
"""
import os
import struct
import sys

SECTOR = 512
ROOT_ENTRIES = 512

DIR_ATTR = 0x10
FILE_ATTR = 0x20
FIXED_TIME = 0x4A21            # 2025-01-01 08:00:00, cosmetic only
FIXED_DATE = 0x5821            # 2024-01-01

# Whole-disk defaults (64 MiB volume, 4 KiB clusters, MBR partition at 1 MiB).
DEFAULT_SPC = 8
DEFAULT_TOTAL_SECTORS = 64 * 1024 * 2
PART_START = 2048

# Bare volume defaults for the ISO boot image: 1.44 MiB FAT12 floppy.
VOLUME_SPC = 1
VOLUME_ROOT_ENTRIES = 224
VOLUME_TOTAL_SECTORS = 2880


def name83(name):
    """Return (8-byte name, 3-byte ext) for an 8.3 file name."""
    if "." in name:
        base, ext = name.rsplit(".", 1)
    else:
        base, ext = name, ""
    if not (1 <= len(base) <= 8) or len(ext) > 3:
        raise ValueError(f"not an 8.3 name: {name!r}")
    return base.upper().ljust(8).encode("ascii"), ext.upper().ljust(3).encode("ascii")


def dirent(name8: bytes, ext3: bytes, attr: int, cluster: int, size: int) -> bytes:
    """Pack one 32-byte FAT directory entry."""
    assert len(name8) == 8 and len(ext3) == 3, (name8, ext3)
    e = bytearray(32)
    e[0:8] = name8
    e[8:11] = ext3
    e[11] = attr
    struct.pack_into("<B", e, 13, 0)           # crtTimeTenth
    struct.pack_into("<H", e, 14, FIXED_TIME)  # crtTime
    struct.pack_into("<H", e, 16, FIXED_DATE)  # crtDate
    struct.pack_into("<H", e, 18, FIXED_DATE)  # last access date
    struct.pack_into("<H", e, 20, cluster >> 16)
    struct.pack_into("<H", e, 22, FIXED_TIME)  # write time
    struct.pack_into("<H", e, 24, FIXED_DATE)  # write date
    struct.pack_into("<H", e, 26, cluster & 0xFFFF)
    struct.pack_into("<I", e, 28, size)
    return bytes(e)


def plan_fat(total_sectors: int, spc: int, root_entries: int):
    """Pick the FAT size (in sectors) so every cluster has an entry.

    Returns (fat_sectors, root_sectors, cluster_count, fat_bits); the FAT type
    follows from the cluster count: < 4085 -> FAT12, <= 65524 -> FAT16.
    """
    root_sectors = root_entries * 32 // SECTOR
    fat_sectors = 1
    while True:
        data_sectors = total_sectors - 1 - 2 * fat_sectors - root_sectors
        if data_sectors <= 0:
            raise ValueError("volume too small")
        clusters = data_sectors // spc
        if clusters < 4085:
            # FAT12 entries are 1.5 bytes each
            if clusters * 3 <= fat_sectors * SECTOR * 2:
                return fat_sectors, root_sectors, clusters, 12
        elif clusters <= 65524:
            if clusters * 2 <= fat_sectors * SECTOR:
                return fat_sectors, root_sectors, clusters, 16
        else:
            raise ValueError(f"volume too large for FAT12/FAT16 ({clusters} clusters)")
        fat_sectors += 1


class FatBuilder:
    def __init__(self, total_sectors: int, spc: int, hidden_sectors: int = 0,
                 root_entries: int = ROOT_ENTRIES):
        self.total_sectors = total_sectors
        self.spc = spc
        self.root_entries = root_entries
        self.hidden_sectors = hidden_sectors
        (self.fat_sectors, self.root_sectors,
         self.cluster_count, self.fat_bits) = plan_fat(total_sectors, spc, root_entries)
        self.data_start = 1 + 2 * self.fat_sectors + self.root_sectors
        self.cluster_bytes = SECTOR * spc
        self.eoc = 0xFFF if self.fat_bits == 12 else 0xFFFF
        self.img = bytearray(total_sectors * SECTOR)
        n_entries = (self.fat_sectors * SECTOR * 2 // 3 if self.fat_bits == 12
                     else self.fat_sectors * SECTOR // 2)
        self.fat = [0] * n_entries
        self.fat[0] = 0xFF8 if self.fat_bits == 12 else 0xFFF8
        self.fat[1] = self.eoc
        self.next_cluster = 2

    def _cluster_offset(self, cluster: int) -> int:
        return (self.data_start + (cluster - 2) * self.spc) * SECTOR

    def alloc_chain(self, data: bytes) -> int:
        """Allocate a cluster chain (at least one cluster) and write `data`."""
        n = max(1, (len(data) + self.cluster_bytes - 1) // self.cluster_bytes)
        first = self.next_cluster
        if first + n > self.cluster_count + 2:
            raise RuntimeError("image full")
        for i in range(n):
            c = first + i
            self.fat[c] = (c + 1) if i + 1 < n else self.eoc
        self.next_cluster += n
        self.write_chain_data(first, data)
        return first

    def write_chain_data(self, first: int, data: bytes) -> None:
        off = self._cluster_offset(first)
        self.img[off:off + len(data)] = data

    def add_dir(self, path: str, parent_cluster: int) -> int:
        """Write directory `path` below `parent_cluster`; return its own cluster."""
        cluster = self.alloc_chain(b"")  # reserve the directory's cluster first
        children = []
        for item in sorted(os.listdir(path)):
            full = os.path.join(path, item)
            base, ext = name83(item)
            if os.path.isdir(full):
                sub = self.add_dir(full, cluster)
                children.append((base, ext, DIR_ATTR, sub, 0))
            else:
                with open(full, "rb") as f:
                    data = f.read()
                first = self.alloc_chain(data) if data else 0
                children.append((base, ext, FILE_ATTR, first, len(data)))

        entries = [
            dirent(b".       ", b"   ", DIR_ATTR, cluster, 0),
            dirent(b"..      ", b"   ", DIR_ATTR, parent_cluster, 0),
        ]
        entries += [dirent(*c) for c in children]
        raw = b"".join(entries)
        if len(raw) > self.cluster_bytes:
            raise RuntimeError(f"directory too large for one cluster: {path}")
        self.write_chain_data(cluster, raw)
        return cluster

    def write_fs(self, stage: str, exclude=()) -> None:
        skip = {name.lower() for name in exclude}
        root = []
        for item in sorted(os.listdir(stage)):
            full = os.path.join(stage, item)
            if item.startswith(".") or item.lower() in skip:
                continue
            base, ext = name83(item)
            if os.path.isdir(full):
                root.append(dirent(base, ext, DIR_ATTR, self.add_dir(full, 0), 0))
            else:
                with open(full, "rb") as f:
                    data = f.read()
                cluster = self.alloc_chain(data) if data else 0
                root.append(dirent(base, ext, FILE_ATTR, cluster, len(data)))
        raw = b"".join(root)
        if len(raw) > self.root_entries * 32:
            raise RuntimeError("root directory too large")
        root_off = (1 + 2 * self.fat_sectors) * SECTOR
        self.img[root_off:root_off + len(raw)] = raw

    def write_meta(self) -> None:
        is_fat12 = self.fat_bits == 12
        media = 0xF0 if is_fat12 else 0xF8
        spt, heads = (18, 2) if is_fat12 else (63, 255)

        # Boot sector: BPB + extended boot record.
        bs = bytearray(SECTOR)
        bs[0:3] = b"\xEB\x3C\x90"
        bs[3:11] = b"SNAKEOS "
        bs[0x0B:0x24] = struct.pack(
            "<HBHBHHBHHHII",
            SECTOR, self.spc, 1, 2, self.root_entries,
            0,                  # total sectors 16 (always use the 32-bit field)
            media, self.fat_sectors, spt, heads, self.hidden_sectors,
            self.total_sectors,
        )
        bs[0x24] = 0x80
        bs[0x25] = 0
        bs[0x26] = 0x29
        struct.pack_into("<I", bs, 0x27, 0x5A4B4E53)
        bs[0x2B:0x36] = b"SNAKEOS-RS "
        bs[0x36:0x3E] = b"FAT12   " if is_fat12 else b"FAT16   "
        bs[0x1FE:0x200] = b"\x55\xAA"
        self.img[0:SECTOR] = bs

        fat_bytes = bytearray(self.fat_sectors * SECTOR)
        if is_fat12:
            for i, v in enumerate(self.fat):
                if v == 0:
                    continue
                off = i * 3 // 2
                if i & 1:
                    fat_bytes[off] = (fat_bytes[off] & 0x0F) | ((v & 0x0F) << 4)
                    fat_bytes[off + 1] = (v >> 4) & 0xFF
                else:
                    fat_bytes[off] = v & 0xFF
                    fat_bytes[off + 1] = (fat_bytes[off + 1] & 0xF0) | ((v >> 8) & 0x0F)
        else:
            for i, v in enumerate(self.fat):
                struct.pack_into("<H", fat_bytes, i * 2, v)
        for n in range(2):
            off = (1 + n * self.fat_sectors) * SECTOR
            self.img[off:off + len(fat_bytes)] = fat_bytes


def build_volume_bytes(stage: str, total_sectors: int = VOLUME_TOTAL_SECTORS,
                       spc: int = VOLUME_SPC, hidden_sectors: int = 0,
                       root_entries: int = VOLUME_ROOT_ENTRIES, exclude=()):
    """Return (raw FAT volume bytes, cluster count).

    `exclude` lists root-level staging names to leave out of the volume (the
    ISO builder uses it to keep the kernel out of the ESP image so it is
    stored only once, in the ISO-9660 tree).
    """
    b = FatBuilder(total_sectors, spc, hidden_sectors, root_entries)
    b.write_fs(stage, exclude)
    b.write_meta()
    return bytes(b.img), b.cluster_count


def build_volume(stage: str, out_path: str, total_sectors: int = VOLUME_TOTAL_SECTORS,
                 spc: int = VOLUME_SPC, root_entries: int = VOLUME_ROOT_ENTRIES) -> int:
    """Write a bare FAT volume (no MBR) suitable as an El Torito boot image."""
    vol, clusters = build_volume_bytes(stage, total_sectors, spc, 0, root_entries)
    os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
    with open(out_path, "wb") as f:
        f.write(vol)
    return clusters


def build(stage: str, out_path: str):
    """Write an MBR-partitioned whole-disk image (partition starts at 1 MiB)."""
    vol, clusters = build_volume_bytes(
        stage, DEFAULT_TOTAL_SECTORS, DEFAULT_SPC, PART_START, ROOT_ENTRIES)

    # Wrap the volume in an MBR: one partition, type 0x0E (FAT16 LBA).
    mbr = bytearray(512)
    struct.pack_into("<I", mbr, 440, 0x534B4E53)  # disk signature
    part = struct.pack(
        "<B3sB3sII",
        0x00, b"\xFE\xFF\xFF", 0x0E, b"\xFE\xFF\xFF",
        PART_START, DEFAULT_TOTAL_SECTORS,
    )
    mbr[446:446 + 16] = part
    mbr[510:512] = b"\x55\xAA"

    disk = bytearray(PART_START * SECTOR) + vol
    disk[0:SECTOR] = mbr

    os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
    with open(out_path, "wb") as f:
        f.write(disk)
    return clusters


if __name__ == "__main__":
    stage, out = sys.argv[1], sys.argv[2]
    clusters = build(stage, out)
    print(f"mkfat: {out} ({os.path.getsize(out)} bytes, {clusters} clusters)")
