#!/usr/bin/env python3
"""Build a dual-boot (BIOS + UEFI) ISO-9660 image from a staging directory (pure Python).

Layout (the kernel is stored exactly once, in the ISO-9660 tree)
  ISO-9660 (ECMA-119) volume with:
    /EFI/BOOT/BOOTX64.EFI   the UEFI loader (visible in the ISO tree)
    /KERNEL.ELF             the kernel (single copy, visible in the ISO tree)
    /EFIBOOT.IMG            a 1.44 MiB FAT12 ESP image holding only the loader
    /BIOSBOOT.IMG           the BIOS stage 2 no-emulation boot image
  and an El Torito boot catalog with two platforms:
    validation entry (platform 0x00 = 80x86 BIOS) + initial entry pointing at
    BIOSBOOT.IMG with no emulation (loaded at load segment 0x0800 = 0x8000);
    section header (platform 0xEF = EFI) + section entry pointing at
    EFIBOOT.IMG with no emulation.

This is the standard live-ISO layout used by Linux distributions: both boot
paths read the kernel from the ISO-9660 filesystem itself. Legacy BIOS
(SeaBIOS included) loads BIOSBOOT.IMG (stage 2 only, linked at 0x8000); stage
2 parses the PVD at LBA 16 and streams /KERNEL.ELF over INT 13h extended CD
reads (2048-byte sectors). UEFI firmware (OVMF included) scans the EFI section
and runs \\EFI\\BOOT\\BOOTX64.EFI from the FAT ESP image; the loader reads
/KERNEL.ELF from the ISO-9660 volume through EFI_BLOCK_IO_PROTOCOL.

Hybrid image (the same file can be written to a USB stick or hard disk):
  the first 32 KiB ISO system area and an appended tail carry
    * LBA 0 (512 B): the hybrid MBR boot sector (src/bios/mbr/src/lib.rs) patched with
      the 512-byte LBA and sector count of BIOSBOOT.IMG, plus a hybrid
      partition table: entry 1 protective 0xEE covering the image, entry 2
      type 0xEF pointing at the EFIBOOT.IMG extent;
    * GPT: primary header at LBA 1, 128 entries at LBA 2..33, backup entries
      and header in the appended tail; the single GPT partition is an EFI
      System Partition (type C12A7328-...) covering the same EFIBOOT.IMG
      extent, so UEFI firmware finds the ESP on a disk as well.
  Booting from disk/USB makes INT 13h and EFI_BLOCK_IO use 512-byte sectors;
  stage 2 and the UEFI loader both translate ISO-9660 block numbers to the
  device's sector size.

Usage: mkiso.py <staging_dir> <out.iso> [esp_mib]
"""
import argparse
import os
import struct
import sys
import zlib

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import mkfat  # noqa: E402
import mkbios  # noqa: E402

SECTOR = 2048
ESP_TOTAL_SECTORS = 2880   # 1.44 MiB FAT12 boot image
ESP_SPC = 1
ESP_ROOT_ENTRIES = 224

# Directory-record date: [years since 1900, month, day, hour, minute, second, gmt]
FIXED_DATE7 = bytes([126, 1, 1, 0, 0, 0, 0])
# 17-byte volume date: YYYYMMDDHHMMSS + hundredths + GMT offset byte
FIXED_DATE17 = b"2026010100000000\x00"

L_PATH_LBA = 19
M_PATH_LBA = 20
FIRST_FREE_LBA = 21

# ---- hybrid (USB / hard disk) layout, all in 512-byte sectors -------------
HYBRID_SECTOR = 512
GPT_NUM_ENTRIES = 128
GPT_ENTRY_SIZE = 128
GPT_ENTRY_SECTORS = (GPT_NUM_ENTRIES * GPT_ENTRY_SIZE) // HYBRID_SECTOR  # 32
# GPT GUIDs are stored mixed-endian (first three fields little-endian).
ESP_TYPE_GUID = bytes.fromhex("28732ac11ff8d211ba4b00a0c93ec93b")  # C12A7328-F81F-11D2-BA4B-00A0C93EC93B
ESP_PART_GUID = bytes.fromhex("534e414b454f5300a1b2c3d4e5f60718")
DISK_GUID = bytes.fromhex("534e414b454f5300a1b2c3d4e5f60719")


def _both16(v: int) -> bytes:
    return struct.pack("<H", v) + struct.pack(">H", v)


def _both32(v: int) -> bytes:
    return struct.pack("<I", v) + struct.pack(">I", v)


def _record(ident: bytes, extent: int, size: int, is_dir: bool) -> bytes:
    """One ISO-9660 directory record; total length is always even."""
    rec = bytearray()
    rec += b"\x00\x00"                 # length placeholder, extended attr length
    rec += _both32(extent)
    rec += _both32(size)
    rec += FIXED_DATE7
    rec += bytes([0x02 if is_dir else 0x00, 0, 0])
    rec += _both16(1)                  # volume sequence number
    rec += bytes([len(ident)]) + ident
    if len(rec) & 1:
        rec += b"\x00"
    rec[0] = len(rec)
    return bytes(rec)


class Node:
    def __init__(self, ident: bytes, is_dir: bool, data: bytes = b""):
        self.ident = ident
        self.is_dir = is_dir
        self.data = data
        self.children = []
        self.parent = None
        self.parent_num = 0
        self.extent = 0
        self.size = 0


def _iso_ident(name: str, is_dir: bool) -> bytes:
    base, ext = mkfat.name83(name)
    base = base.strip()
    ext = ext.strip()
    if is_dir:
        return base
    return base + (b"." + ext if ext else b"") + b";1"


def _fill_dir(node: Node, path: str) -> None:
    for item in sorted(os.listdir(path)):
        if item.startswith("."):
            continue
        full = os.path.join(path, item)
        if os.path.isdir(full):
            child = Node(_iso_ident(item, True), True)
            _fill_dir(child, full)
        else:
            with open(full, "rb") as f:
                child = Node(_iso_ident(item, False), False, f.read())
        node.children.append(child)
    node.children.sort(key=lambda c: c.ident)


def _collect_dirs(root: Node):
    """Breadth-first order = path-table order (level, parent number, name)."""
    root.parent = root
    root.parent_num = 1
    ordered = [root]
    i = 0
    while i < len(ordered):
        node = ordered[i]
        i += 1
        for child in node.children:
            if child.is_dir:
                child.parent = node
                child.parent_num = len(ordered) + 1
                ordered.append(child)
    return ordered


def _path_table(dirs, big_endian: bool) -> bytes:
    fmt_u32 = ">I" if big_endian else "<I"
    fmt_u16 = ">H" if big_endian else "<H"
    out = bytearray()
    for idx, node in enumerate(dirs, start=1):
        ident = b"\x00" if idx == 1 else node.ident
        parent = 1 if idx == 1 else node.parent_num
        out.append(len(ident))
        out.append(0)  # extended attribute record length
        out += struct.pack(fmt_u32, node.extent)
        out += struct.pack(fmt_u16, parent)
        out += ident
        if len(ident) & 1:
            out.append(0)
    return bytes(out)


def _dir_bytes(node: Node) -> bytes:
    parts = [
        _record(b"\x00", node.extent, SECTOR, True),
        _record(b"\x01", node.parent.extent, SECTOR, True),
    ]
    for child in node.children:
        parts.append(_record(child.ident, child.extent, child.size, child.is_dir))
    out = bytearray()
    for part in parts:
        # a directory record must not straddle a sector boundary
        if (len(out) % SECTOR) + len(part) > SECTOR:
            out += b"\x00" * (SECTOR - (len(out) % SECTOR))
        out += part
    if len(out) > SECTOR:
        raise RuntimeError("directory content exceeds one ISO sector")
    out += b"\x00" * (SECTOR - len(out))
    return bytes(out)


def _pvd(total_sectors: int, root: Node, path_size: int) -> bytes:
    pvd = bytearray(SECTOR)
    pvd[0] = 1
    pvd[1:6] = b"CD001"
    pvd[6] = 1
    pvd[8:40] = b"SNAKEOS-RS".ljust(32, b" ")
    pvd[40:72] = b"SNAKEOS-RS".ljust(32, b" ")
    pvd[80:88] = _both32(total_sectors)
    pvd[120:124] = _both16(1)          # volume set size
    pvd[124:128] = _both16(1)          # volume sequence number
    pvd[128:132] = _both16(SECTOR)     # logical block size
    pvd[132:140] = _both32(path_size)
    struct.pack_into("<I", pvd, 140, L_PATH_LBA)
    struct.pack_into(">I", pvd, 148, M_PATH_LBA)
    root_rec = _record(b"\x00", root.extent, SECTOR, True)
    assert len(root_rec) == 34, len(root_rec)
    pvd[156:190] = root_rec
    pvd[190:318] = b"SNAKEOS-RS".ljust(128, b" ")
    pvd[318:446] = b"SNAKEOS-RS".ljust(128, b" ")
    pvd[446:574] = b"SNAKEOS-RS".ljust(128, b" ")
    pvd[574:702] = b"SNAKEOS-RS MKISO".ljust(128, b" ")
    pvd[702:739] = b" " * 37           # copyright file id
    pvd[739:776] = b" " * 37           # abstract file id
    pvd[776:813] = b" " * 37           # bibliographic file id
    pvd[813:830] = FIXED_DATE17        # creation
    pvd[830:847] = FIXED_DATE17        # modification
    pvd[847:864] = b"0" * 16 + b"\x00"  # expiration: not specified
    pvd[864:881] = b"0" * 16 + b"\x00"  # effective: not specified
    pvd[881] = 1                       # file structure version
    return bytes(pvd)


def _boot_record(catalog_lba: int) -> bytes:
    br = bytearray(SECTOR)
    br[0] = 0
    br[1:6] = b"CD001"
    br[6] = 1
    br[7:39] = b"EL TORITO SPECIFICATION".ljust(32, b"\x00")
    struct.pack_into("<I", br, 71, catalog_lba)
    return bytes(br)


def _terminator() -> bytes:
    term = bytearray(SECTOR)
    term[0] = 0xFF
    term[1:6] = b"CD001"
    term[6] = 1
    return bytes(term)


def _boot_catalog(bios_lba: int, bios_image: bytes,
                  esp_lba: int, esp_image: bytes) -> bytes:
    cat = bytearray(SECTOR)

    # Validation entry: platform ID 0x00 = 80x86 (BIOS).
    val = bytearray(32)
    val[0] = 0x01
    val[1] = 0x00
    val[4:14] = b"SNAKEOS-RS"
    val[30] = 0x55
    val[31] = 0xAA
    # Checksum covers the whole 32-byte entry (with the checksum field zeroed).
    checksum = (-sum(struct.unpack("<16H", val))) & 0xFFFF
    struct.pack_into("<H", val, 28, checksum)
    cat[0:32] = val

    # Initial/Default entry: bootable, no emulation, loaded at 0x0800:0 (0x8000).
    entry = bytearray(32)
    entry[0] = 0x88
    entry[1] = 0x00                  # no emulation
    struct.pack_into("<H", entry, 2, 0x0800)  # load segment (linear 0x8000)
    bios_sectors = len(bios_image) // 512
    if bios_sectors > 0xFFFF:
        raise ValueError("BIOS boot image too large for El Torito sector count")
    struct.pack_into("<H", entry, 6, bios_sectors)
    struct.pack_into("<I", entry, 8, bios_lba)
    cat[32:64] = entry

    # Section header: final (0x91), platform 0xEF (EFI), one entry.
    sh = bytearray(32)
    sh[0] = 0x91
    sh[1] = 0xEF
    struct.pack_into("<H", sh, 2, 1)
    sh[4:14] = b"SNAKEOS-RS"
    cat[64:96] = sh

    # Section entry (EFI): bootable, no emulation, whole FAT image.
    efi = bytearray(32)
    efi[0] = 0x88
    efi[1] = 0x00
    sectors = len(esp_image) // 512
    if sectors > 0xFFFF:
        raise ValueError("EFI boot image too large for El Torito sector count")
    struct.pack_into("<H", efi, 6, sectors)
    struct.pack_into("<I", efi, 8, esp_lba)
    cat[96:128] = efi
    return bytes(cat)


def _gpt_entries(esp_first: int, esp_last: int) -> bytes:
    """128-entry GPT array with a single EFI System Partition entry."""
    entries = bytearray(GPT_NUM_ENTRIES * GPT_ENTRY_SIZE)
    entry = bytearray(GPT_ENTRY_SIZE)
    entry[0:16] = ESP_TYPE_GUID
    entry[16:32] = ESP_PART_GUID
    struct.pack_into("<Q", entry, 32, esp_first)
    struct.pack_into("<Q", entry, 40, esp_last)
    struct.pack_into("<Q", entry, 48, 0)          # attributes
    name = "EFI System".encode("utf-16le")
    entry[56:56 + len(name)] = name
    entries[0:GPT_ENTRY_SIZE] = entry
    return bytes(entries)


def _gpt_header(current_lba: int, backup_lba: int, first_usable: int,
                last_usable: int, entries_lba: int, entries_crc: int) -> bytes:
    hdr = bytearray(HYBRID_SECTOR)
    hdr[0:8] = b"EFI PART"
    struct.pack_into("<I", hdr, 8, 0x00010000)    # revision 1.0
    struct.pack_into("<I", hdr, 12, 92)           # header size
    struct.pack_into("<I", hdr, 20, 0)            # reserved
    struct.pack_into("<Q", hdr, 24, current_lba)
    struct.pack_into("<Q", hdr, 32, backup_lba)
    struct.pack_into("<Q", hdr, 40, first_usable)
    struct.pack_into("<Q", hdr, 48, last_usable)
    hdr[56:72] = DISK_GUID
    struct.pack_into("<Q", hdr, 72, entries_lba)
    struct.pack_into("<I", hdr, 80, GPT_NUM_ENTRIES)
    struct.pack_into("<I", hdr, 84, GPT_ENTRY_SIZE)
    struct.pack_into("<I", hdr, 88, entries_crc)
    crc = zlib.crc32(bytes(hdr[:92])) & 0xFFFFFFFF
    struct.pack_into("<I", hdr, 16, crc)
    return bytes(hdr)


def _hybrid_mbr(mbr_code: bytes, bios_lba: int, bios_sectors: int,
                total_512: int, esp_first: int, esp_sectors: int) -> bytes:
    """Build the 512-byte MBR: boot code (patched) + hybrid partition table."""
    if len(mbr_code) > 440:
        raise ValueError(f"MBR boot code too large: {len(mbr_code)} bytes")
    sector = bytearray(HYBRID_SECTOR)
    sector[:len(mbr_code)] = mbr_code
    idx = mbr_code.index(mkbios.MBR_MAGIC)
    struct.pack_into("<I", sector, idx + mkbios.MBR_LBA_OFFSET, bios_lba)
    struct.pack_into("<H", sector, idx + mkbios.MBR_SECTORS_OFFSET, bios_sectors)

    # Entry 1: protective 0xEE covering the image; bootable flag set so picky
    # BIOSes still see an active partition. This is what makes the kernel's
    # partition probe pick the GPT (which holds the ESP entry).
    e1 = bytearray(16)
    e1[0] = 0x80
    e1[1:4] = bytes([0x00, 0x02, 0x00])
    e1[4] = 0xEE
    e1[5:8] = bytes([0xFF, 0xFF, 0xFF])
    struct.pack_into("<I", e1, 8, 1)
    struct.pack_into("<I", e1, 12, total_512 - 1)
    sector[446:462] = e1

    # Entry 2: 0xEF alias of the same EFIBOOT.IMG extent for UEFI firmware
    # that only understands MBR partition types (hybrid MBR).
    e2 = bytearray(16)
    e2[1:4] = bytes([0xFE, 0xFF, 0xFF])
    e2[4] = 0xEF
    e2[5:8] = bytes([0xFE, 0xFF, 0xFF])
    struct.pack_into("<I", e2, 8, esp_first)
    struct.pack_into("<I", e2, 12, esp_sectors)
    sector[462:478] = e2

    sector[510] = 0x55
    sector[511] = 0xAA
    return bytes(sector)


def build_iso(stage: str, out_path: str, esp_total_sectors: int = ESP_TOTAL_SECTORS,
              esp_spc: int = ESP_SPC, bios_image: bytes = None,
              save_bios_image: str = None, mbr_code: bytes = None) -> dict:
    # The kernel and optional initrd live once, in the ISO-9660 tree; the ESP
    # image only carries the UEFI loader (Linux live-ISO layout).
    esp, _ = mkfat.build_volume_bytes(
        stage, esp_total_sectors, esp_spc, 0, ESP_ROOT_ENTRIES,
        exclude=("kernel.elf", "initrd.img"),
    )
    if len(esp) % 512 or len(esp) // 512 > 0xFFFF:
        raise ValueError("bad EFI boot image size")
    if bios_image is None:
        bios_image = mkbios.build_image(save_bios_image)
    if not bios_image or len(bios_image) % 512:
        raise ValueError("BIOS boot image must be a non-empty multiple of 512 bytes")
    if mbr_code is None:
        mbr_code = mkbios.build_mbr()

    root = Node(b"", True)
    _fill_dir(root, stage)
    esp_node = Node(b"EFIBOOT.IMG;1", False, esp)
    bios_node = Node(b"BIOSBOOT.IMG;1", False, bios_image)
    root.children.append(esp_node)
    root.children.append(bios_node)
    root.children.sort(key=lambda c: c.ident)

    dirs = _collect_dirs(root)

    next_lba = FIRST_FREE_LBA
    for node in dirs:
        node.extent = next_lba
        node.size = SECTOR
        next_lba += 1

    files = []
    for node in dirs:
        for child in node.children:
            if not child.is_dir:
                files.append(child)
    for f in files:
        f.extent = next_lba
        f.size = len(f.data)
        next_lba += max(1, (len(f.data) + SECTOR - 1) // SECTOR)

    catalog_lba = next_lba
    next_lba += 1
    total_sectors = next_lba

    # EDK2's El Torito driver counts a no-emulation entry's SectorCount in
    # 2 KiB blocks, so its logical partition is 4x the image's 512-byte sector
    # count. Pad the ISO so that partition stays inside the media; the FAT
    # filesystem itself is sized by its BPB and ignores the padding.
    min_total = max(esp_node.extent + len(esp) // 512,
                    bios_node.extent + (len(bios_image) + SECTOR - 1) // SECTOR)
    if total_sectors < min_total:
        total_sectors = min_total

    l_path = _path_table(dirs, False)
    m_path = _path_table(dirs, True)
    if len(l_path) > SECTOR:
        raise RuntimeError("path table exceeds one sector")

    # Hybrid layout: the ISO volume stays as computed; append a tail for the
    # backup GPT (entries + header + 3 spare sectors, rounded to 2048).
    iso_total_512 = total_sectors * 4
    total_512 = iso_total_512 + GPT_ENTRY_SECTORS + 4
    first_usable = GPT_ENTRY_SECTORS + 2           # 34
    last_usable = total_512 - GPT_ENTRY_SECTORS - 2
    backup_entries_lba = total_512 - 1 - GPT_ENTRY_SECTORS
    esp_first = esp_node.extent * 4
    esp_sectors = len(esp) // 512
    esp_last = esp_first + esp_sectors - 1
    if esp_first < first_usable or esp_last > last_usable:
        raise RuntimeError("EFI boot image lies outside the GPT usable range")
    entries = _gpt_entries(esp_first, esp_last)
    entries_crc = zlib.crc32(entries) & 0xFFFFFFFF
    primary_hdr = _gpt_header(1, total_512 - 1, first_usable, last_usable,
                              2, entries_crc)
    backup_hdr = _gpt_header(total_512 - 1, 1, first_usable, last_usable,
                             backup_entries_lba, entries_crc)
    mbr = _hybrid_mbr(mbr_code, bios_node.extent * 4, len(bios_image) // 512,
                      total_512, esp_first, esp_sectors)

    img = bytearray(total_512 * HYBRID_SECTOR)
    for node in dirs:
        off = node.extent * SECTOR
        img[off:off + SECTOR] = _dir_bytes(node)
    for f in files:
        off = f.extent * SECTOR
        img[off:off + len(f.data)] = f.data

    img[L_PATH_LBA * SECTOR:L_PATH_LBA * SECTOR + len(l_path)] = l_path
    img[M_PATH_LBA * SECTOR:M_PATH_LBA * SECTOR + len(m_path)] = m_path
    img[16 * SECTOR:17 * SECTOR] = _pvd(total_sectors, root, len(l_path))
    img[17 * SECTOR:18 * SECTOR] = _boot_record(catalog_lba)
    img[18 * SECTOR:19 * SECTOR] = _terminator()
    img[catalog_lba * SECTOR:(catalog_lba + 1) * SECTOR] = _boot_catalog(
        bios_node.extent, bios_image, esp_node.extent, esp
    )

    # Hybrid boot structures: MBR at LBA 0, primary GPT at LBA 1..33, backup
    # GPT in the appended tail.
    img[0:HYBRID_SECTOR] = mbr
    img[1 * HYBRID_SECTOR:2 * HYBRID_SECTOR] = primary_hdr
    img[2 * HYBRID_SECTOR:2 * HYBRID_SECTOR + len(entries)] = entries
    backup_off = backup_entries_lba * HYBRID_SECTOR
    img[backup_off:backup_off + len(entries)] = entries
    img[(total_512 - 1) * HYBRID_SECTOR:total_512 * HYBRID_SECTOR] = backup_hdr

    os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
    with open(out_path, "wb") as f:
        f.write(img)
    return {
        "total_sectors": total_sectors,
        "total_512": total_512,
        "esp_lba": esp_node.extent,
        "esp_lba_512": esp_first,
        "bios_lba": bios_node.extent,
        "bios_lba_512": bios_node.extent * 4,
        "catalog_lba": catalog_lba,
        "files": [(f.ident.decode("ascii"), f.extent, f.size) for f in files],
    }


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Build a dual-boot hybrid ISO-9660 image (legacy BIOS El Torito "
            "no-emulation + UEFI FAT12 ESP image + MBR/GPT hybrid partitions). "
            "Staging dir must contain kernel.elf and EFI/BOOT/BOOTX64.EFI. "
            "Also writes BIOSBOOT.IMG next to OUT and compiles stage 2/MBR."
        ),
    )
    parser.add_argument("stage", metavar="staging_dir", help="staging directory holding kernel.elf and EFI/BOOT/BOOTX64.EFI")
    parser.add_argument("out", metavar="out.iso", help="output ISO image path")
    parser.add_argument(
        "esp_mib",
        nargs="?",
        type=float,
        default=None,
        metavar="esp_mib",
        help="size of the embedded FAT12 ESP image in MiB (default: built-in 1.44 MiB layout)",
    )
    args = parser.parse_args(argv)
    stage, out = args.stage, args.out
    esp_sectors = int(args.esp_mib * 1024 * 1024 // 512) if args.esp_mib is not None else ESP_TOTAL_SECTORS
    bios_img_path = os.path.join(os.path.dirname(os.path.abspath(out)), "BIOSBOOT.IMG")
    bios_image = mkbios.build_image(bios_img_path)
    info = build_iso(stage, out, esp_sectors, bios_image=bios_image)
    print(f"mkiso: {out} ({os.path.getsize(out)} bytes, {info['total_sectors']} sectors)")
    for name, lba, size in info["files"]:
        print(f"  {name:<16} lba {lba:<6} {size} bytes")
    print(f"  boot catalog lba {info['catalog_lba']}, EFI image lba {info['esp_lba']}, "
          f"BIOS image lba {info['bios_lba']} (saved to {bios_img_path})")
    print(f"  hybrid: MBR + GPT, ESP lba {info['esp_lba_512']} (512 B sectors), "
          f"image {info['total_512']} x 512 B sectors")
    return 0


if __name__ == "__main__":
    sys.exit(main())
