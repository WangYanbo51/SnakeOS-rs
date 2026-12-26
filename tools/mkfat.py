#!/usr/bin/env python3
"""Build bootable FAT12/FAT16 images and FAT32 data volumes (no external tools).

Entry points:

* ``build(stage, out_path)``        whole-disk image: MBR + 64 MiB FAT16 volume
                                    (what QEMU exposes as a virtio disk)
* ``build_volume(stage, out_path)`` bare FAT volume without an MBR
                                    (used as the El Torito EFI boot image
                                    embedded in the ISO by tools/mkiso.py;
                                    defaults to a 1.44 MiB FAT12 "floppy")
* ``build_fat32_volume_bytes(...)`` FAT32 data volume for the NVMe/SATA test
                                    disks (tools/mkdisk.py wraps it in a
                                    partition table; stage 6d)

The FAT type (12 or 16) is chosen from the cluster count, as the spec
requires. Only 8.3 names are supported (UPPERCASE); that is deliberate: the
ESP layout is fixed and small (EFI/BOOT/BOOTX64.EFI on the ISO ESP image,
which excludes KERNEL.ELF; disk images also carry KERNEL.ELF).

The FAT32 data volume is a fixed test fixture matching the kernel's disk
self-test constants in src/kernel/src/fs/fat32.rs: volume label ``SNAKEOS-RS``,
root files ``HELLO.TXT`` and ``DOCS/README.TXT``, plus the user-program
fixture ``BIN/HELLO.ELF`` from tools/mkuser.py (stage 7.0 skeleton, 8.3 short
name only, no LFN).

Usage: mkfat.py <staging_dir> <out.img>
"""
import argparse
import os
import struct
import sys

import mkuser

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

# FAT32 data-volume fixture (stage 6d): contents must match src/kernel/src/fs/fat32.rs.
VOLUME_ATTR = 0x08
FAT32_RESERVED = 32
FAT32_NUM_FATS = 2
FAT32_SPC = 1
FAT32_FSINFO_SECTOR = 1
FAT32_BACKUP_BOOT_SECTOR = 6
FAT32_LABEL = b"SNAKEOS-RS "
FAT32_EOC = 0x0FFFFFFF
FAT32_HELLO = b"Hello from FAT32!\n"
FAT32_README = b"SnakeOS FAT32 test volume\n"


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


def plan_fat32(total_sectors: int, spc: int, reserved: int = FAT32_RESERVED,
               num_fats: int = FAT32_NUM_FATS):
    """Pick the FAT32 size (in sectors) so every cluster has a 4-byte entry.

    Returns (fat_sectors, cluster_count). Unlike plan_fat() this does not
    require the >= 65525-cluster threshold: the test volume is deliberately
    small (a 16 MiB partition) and the kernel only needs a valid FAT32 BPB.
    """
    fat_sectors = 1
    while True:
        data_sectors = total_sectors - reserved - num_fats * fat_sectors
        if data_sectors <= 0:
            raise ValueError("volume too small")
        clusters = data_sectors // spc
        if clusters >= 2 and clusters * 4 <= fat_sectors * SECTOR:
            return fat_sectors, clusters
        fat_sectors += 1


class Fat32Builder:
    """Minimal FAT32 volume builder (one root cluster, 8.3 names only)."""

    def __init__(self, total_sectors: int, spc: int = FAT32_SPC,
                 hidden_sectors: int = 0, label: bytes = FAT32_LABEL,
                 reserved: int = FAT32_RESERVED, num_fats: int = FAT32_NUM_FATS):
        if total_sectors > 0xFFFFFFFF:
            raise ValueError("FAT32 volume exceeds 32-bit sector count")
        if len(label) != 11:
            raise ValueError("volume label must be 11 bytes")
        self.total_sectors = total_sectors
        self.spc = spc
        self.hidden_sectors = hidden_sectors
        self.label = label
        self.reserved = reserved
        self.num_fats = num_fats
        (self.fat_sectors, self.cluster_count) = plan_fat32(
            total_sectors, spc, reserved, num_fats)
        self.data_start = reserved + num_fats * self.fat_sectors
        self.cluster_bytes = SECTOR * spc
        self.img = bytearray(total_sectors * SECTOR)
        n_entries = self.fat_sectors * SECTOR // 4
        self.fat = [0] * n_entries
        self.fat[0] = 0x0FFFFFF8
        self.fat[1] = FAT32_EOC
        self.next_cluster = 2
        self.root_cluster = self.reserve_chain(1)

    def _cluster_offset(self, cluster: int) -> int:
        return (self.data_start + (cluster - 2) * self.spc) * SECTOR

    def _chain(self, first: int) -> list:
        out = []
        c = first
        while True:
            out.append(c)
            nxt = self.fat[c] & 0x0FFFFFFF
            if nxt >= 0x0FFFFFF8:
                break
            c = nxt
        return out

    def reserve_chain(self, n: int) -> int:
        n = max(1, n)
        first = self.next_cluster
        if first + n > self.cluster_count + 2:
            raise RuntimeError("FAT32 image full")
        for i in range(n):
            c = first + i
            self.fat[c] = (c + 1) if i + 1 < n else FAT32_EOC
        self.next_cluster += n
        return first

    def write_chain_data(self, first: int, data: bytes) -> None:
        """Write `data` across the chain starting at `first`, extending it."""
        need = max(1, (len(data) + self.cluster_bytes - 1) // self.cluster_bytes)
        chain = self._chain(first)
        while len(chain) < need:
            extra = self.reserve_chain(need - len(chain))
            self.fat[chain[-1]] = extra
            chain += self._chain(extra)
        for i, c in enumerate(chain):
            chunk = data[i * self.cluster_bytes:(i + 1) * self.cluster_bytes]
            if not chunk:
                break
            off = self._cluster_offset(c)
            self.img[off:off + len(chunk)] = chunk

    def alloc_chain(self, data: bytes) -> int:
        need = max(1, (len(data) + self.cluster_bytes - 1) // self.cluster_bytes)
        first = self.reserve_chain(need)
        if data:
            self.write_chain_data(first, data)
        return first

    def add_entry(self, parent_cluster: int, item) -> bytes:
        kind = item[0]
        if kind == "file":
            _, name, data = item
            base, ext = name83(name)
            cluster = self.alloc_chain(data) if data else 0
            return dirent(base, ext, FILE_ATTR, cluster, len(data))
        _, name, children = item
        cluster = self.reserve_chain(1)
        dotdot = 0 if parent_cluster == self.root_cluster else parent_cluster
        entries = [
            dirent(b".       ", b"   ", DIR_ATTR, cluster, 0),
            dirent(b"..      ", b"   ", DIR_ATTR, dotdot, 0),
        ]
        for child in children:
            entries.append(self.add_entry(cluster, child))
        self.write_chain_data(cluster, b"".join(entries))
        base, ext = name83(name)
        return dirent(base, ext, DIR_ATTR, cluster, 0)

    def write_tree(self, items) -> None:
        entries = [dirent(self.label[:8], self.label[8:11], VOLUME_ATTR, 0, 0)]
        for item in items:
            entries.append(self.add_entry(self.root_cluster, item))
        self.write_chain_data(self.root_cluster, b"".join(entries))

    def write_meta(self) -> None:
        bs = bytearray(SECTOR)
        bs[0:3] = b"\xEB\x58\x90"
        bs[3:11] = b"SNAKEOS "
        struct.pack_into("<HBHB", bs, 0x0B, SECTOR, self.spc, self.reserved,
                         self.num_fats)
        struct.pack_into("<HHBHHH", bs, 0x11,
                         0,            # root entries (0 for FAT32)
                         0,            # total sectors 16 (0 -> use 32-bit)
                         0xF8,         # media descriptor
                         0,            # FAT size 16 (0 -> use 32-bit)
                         63, 255)      # sectors/track, heads (cosmetic)
        struct.pack_into("<II", bs, 0x1C, self.hidden_sectors, self.total_sectors)
        struct.pack_into("<I", bs, 0x24, self.fat_sectors)
        struct.pack_into("<H", bs, 0x28, 0)      # extended flags
        struct.pack_into("<H", bs, 0x2A, 0)      # filesystem version
        struct.pack_into("<I", bs, 0x2C, self.root_cluster)
        struct.pack_into("<H", bs, 0x30, FAT32_FSINFO_SECTOR)
        struct.pack_into("<H", bs, 0x32, FAT32_BACKUP_BOOT_SECTOR)
        bs[0x40] = 0x80                          # drive number
        bs[0x42] = 0x29                          # extended boot signature
        struct.pack_into("<I", bs, 0x43, 0x5A4B4E53)
        bs[0x47:0x52] = self.label
        bs[0x52:0x5A] = b"FAT32   "
        bs[0x1FE:0x200] = b"\x55\xAA"
        self.img[0:SECTOR] = bs
        backup_off = FAT32_BACKUP_BOOT_SECTOR * SECTOR
        self.img[backup_off:backup_off + SECTOR] = bs

        used = sum(1 for c in range(2, self.cluster_count + 2) if self.fat[c] != 0)
        free = self.cluster_count - used
        next_free = 0xFFFFFFFF
        for c in range(2, self.cluster_count + 2):
            if self.fat[c] == 0:
                next_free = c
                break
        fi = bytearray(SECTOR)
        fi[0:4] = b"RRaA"
        fi[484:488] = b"rrAa"
        struct.pack_into("<II", fi, 488, free, next_free)
        struct.pack_into("<I", fi, 508, 0xAA550000)
        fsinfo_off = FAT32_FSINFO_SECTOR * SECTOR
        self.img[fsinfo_off:fsinfo_off + SECTOR] = fi
        fi_backup_off = (FAT32_FSINFO_SECTOR + FAT32_BACKUP_BOOT_SECTOR) * SECTOR
        self.img[fi_backup_off:fi_backup_off + SECTOR] = fi

        fat_bytes = bytearray(self.fat_sectors * SECTOR)
        for i, v in enumerate(self.fat):
            if v:
                struct.pack_into("<I", fat_bytes, i * 4, v)
        for n in range(self.num_fats):
            off = (self.reserved + n * self.fat_sectors) * SECTOR
            self.img[off:off + len(fat_bytes)] = fat_bytes


def build_fat32_volume_bytes(total_sectors: int, spc: int = FAT32_SPC,
                             hidden_sectors: int = 0, label: bytes = FAT32_LABEL,
                             bin_files=None):
    """Return (raw FAT32 volume bytes, cluster count) for the data-disk fixture.

    Contents match src/kernel/src/fs/fat32.rs: HELLO.TXT in the root and
    DOCS/README.TXT in a subdirectory. `bin_files` (name -> bytes, 8.3 names)
    is written as /BIN/*.ELF; it defaults to the placeholder HELLO.ELF from
    tools/mkuser.py so every data disk carries the stage 7 user-program path.
    """
    if bin_files is None:
        bin_files = mkuser.default_bin_files()
    items = [
        ("file", "HELLO.TXT", FAT32_HELLO),
        ("dir", "DOCS", [
            ("file", "README.TXT", FAT32_README),
        ]),
    ]
    if bin_files:
        items.append(("dir", mkuser.BIN_DIR_NAME, [
            ("file", name, data) for name, data in sorted(bin_files.items())
        ]))
    b = Fat32Builder(total_sectors, spc, hidden_sectors, label)
    b.write_tree(items)
    b.write_meta()
    return bytes(b.img), b.cluster_count


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Build a bootable MBR + FAT16 disk image from a staging directory "
            "(build(stage, out): EFI/BOOT/BOOTX64.EFI and optional kernel/initrd). "
            "Other builders in this module (build_volume, FAT32) are used by "
            "mkiso.py and mkdisk.py."
        ),
    )
    parser.add_argument("stage", metavar="staging_dir", help="directory tree to place on the FAT filesystem")
    parser.add_argument("out", metavar="out.img", help="output raw disk image path")
    args = parser.parse_args(argv)
    clusters = build(args.stage, args.out)
    print(f"mkfat: {args.out} ({os.path.getsize(args.out)} bytes, {clusters} clusters)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
