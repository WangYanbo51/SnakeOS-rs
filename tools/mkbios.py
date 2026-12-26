#!/usr/bin/env python3
"""Build the legacy-BIOS boot image (El Torito no-emulation boot image).

The image holds only stage 2: a real-mode / 32-bit / 64-bit trampoline linked
at 0x8000 that reads the kernel from the ISO-9660 volume (see
src/bios/src/lib.rs). The El Torito no-emulation entry loads it at load segment
0x0800 (linear 0x8000); the image is padded to a 2048-byte CD sector boundary
and the catalog's sector count is its length in 512-byte units.

stage 2 is a Rust `global_asm!` block (src/bios/src/lib.rs) assembled with the
project-local rustc + rust-lld + rust-objcopy, so no external assembler is
required. `src/bios/mbr/src/lib.rs` is the 512-byte hybrid-MBR boot sector that reads
stage 2 from its fixed LBA when the same ISO is written to a USB stick or a
hard disk; mkiso.py patches its LBA/sector-count fields and appends the
partition table.

Usage: mkbios.py <out.img>
"""
import argparse
import os
import struct
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIOS_DIR = os.path.join(ROOT, "src", "bios")
SECTOR = 512
ALIGN = 2048                    # CD sector size / no-emulation alignment
STAGE2_BASE = 0x8000
STAGE2_MAX_BYTES = 0x18000 - STAGE2_BASE   # program headers are copied to 0x18000

# Hybrid MBR boot sector (src/bios/mbr/src/lib.rs): the code+data must stay below the
# partition table at offset 446 (440 leaves room for the disk signature).
MBR_MAX_BYTES = 440
# Marker at the start of the patch block: magic (8 B), bios_lba (u32, 512-byte
# LBA of BIOSBOOT.IMG), bios_sectors (u16, length in 512-byte sectors).
MBR_MAGIC = b"SNKMBR\x01\x00"
MBR_LBA_OFFSET = len(MBR_MAGIC)
MBR_SECTORS_OFFSET = len(MBR_MAGIC) + 4


def _tools():
    """Locate rustc, rust-lld and rust-objcopy inside the project toolchain."""
    tc_root = os.path.join(ROOT, ".tools", "toolchain", "rustup", "toolchains")
    if not os.path.isdir(tc_root):
        raise RuntimeError(f"project toolchain not found at {tc_root}")
    exe = ".exe" if os.name == "nt" else ""
    for name in sorted(os.listdir(tc_root)):
        bin_dir = os.path.join(tc_root, name, "bin")
        rustc = os.path.join(bin_dir, "rustc" + exe)
        if not os.path.isfile(rustc):
            continue
        for host in ("x86_64-pc-windows-gnu", "x86_64-pc-windows-msvc", "x86_64-unknown-linux-gnu"):
            host_bin = os.path.join(tc_root, name, "lib", "rustlib", host, "bin")
            lld = os.path.join(host_bin, "rust-lld" + exe)
            objcopy = os.path.join(host_bin, "rust-objcopy" + exe)
            if os.path.isfile(lld) and os.path.isfile(objcopy):
                return rustc, lld, objcopy
    raise RuntimeError("rustc / rust-lld / rust-objcopy not found in the project toolchain")


def _compile(rel_src: str, ld_name: str, out_dir: str, externs=None) -> bytes:
    rustc, lld, objcopy = _tools()
    env = dict(os.environ)
    env["RUSTUP_HOME"] = os.path.join(ROOT, ".tools", "toolchain", "rustup")
    env["CARGO_HOME"] = os.path.join(ROOT, ".tools", "toolchain", "cargo")
    src = os.path.join(BIOS_DIR, rel_src)
    ld = os.path.join(BIOS_DIR, ld_name)
    # Keep intermediate artefacts flat in out_dir even though sources live
    # in standard <crate>/src/lib.rs subdirectories.
    base = os.path.basename(rel_src)
    obj = os.path.join(out_dir, base + ".o")
    elf = os.path.join(out_dir, base + ".elf")
    raw = os.path.join(out_dir, base + ".bin")

    extra = []
    for name, path in (externs or {}).items():
        extra += ["--extern", f"{name}={path}"]
    r = subprocess.run(
        [rustc, "--target", "x86_64-unknown-none", "--edition", "2021",
         "--crate-type", "lib", "--emit=obj", "-O", "-C", "panic=abort",
         "-o", obj, src] + extra,
        env=env, capture_output=True, text=True,
    )
    if r.returncode != 0:
        raise RuntimeError(f"assembling {rel_src} failed:\n{r.stderr}")
    r = subprocess.run([lld, "-flavor", "gnu", "-T", ld, "-o", elf, obj],
                       env=env, capture_output=True, text=True)
    if r.returncode != 0:
        raise RuntimeError(f"linking {rel_src} failed:\n{r.stderr}")
    r = subprocess.run([objcopy, "-O", "binary", elf, raw],
                       env=env, capture_output=True, text=True)
    if r.returncode != 0:
        raise RuntimeError(f"objcopy {rel_src} failed:\n{r.stderr}")
    with open(raw, "rb") as f:
        return f.read()


def build_image(out_path=None) -> bytes:
    """Assemble stage 2 into the El Torito no-emulation boot image."""
    with tempfile.TemporaryDirectory(prefix="snake-bios-") as tmp:
        # stage2's compile-time assertions compare its layout constants with
        # the real boot-abi definitions, so the ABI crate is built first.
        rustc, _, _ = _tools()
        env = dict(os.environ)
        env["RUSTUP_HOME"] = os.path.join(ROOT, ".tools", "toolchain", "rustup")
        env["CARGO_HOME"] = os.path.join(ROOT, ".tools", "toolchain", "cargo")
        abi_rlib = os.path.join(tmp, "libboot_abi.rlib")
        r = subprocess.run(
            [rustc, "--target", "x86_64-unknown-none", "--edition", "2021",
             "--crate-type", "rlib", "--crate-name", "boot_abi", "-O",
             "-o", abi_rlib, os.path.join(ROOT, "src", "boot-abi", "src", "lib.rs")],
            env=env, capture_output=True, text=True,
        )
        if r.returncode != 0:
            raise RuntimeError(f"building boot-abi for stage2 failed:\n{r.stderr}")
        stage2 = _compile("src/lib.rs", "stage2.ld", tmp, {"boot_abi": abi_rlib})

    if len(stage2) > STAGE2_MAX_BYTES:
        raise ValueError(
            f"stage2 is too large: {len(stage2)} > {STAGE2_MAX_BYTES} bytes"
        )
    pad = (-len(stage2)) % ALIGN
    img = stage2 + b"\x00" * pad

    if out_path:
        os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
        with open(out_path, "wb") as f:
            f.write(img)
    return img


def build_mbr(out_path=None) -> bytes:
    """Assemble the hybrid MBR boot sector code (without partition table)."""
    with tempfile.TemporaryDirectory(prefix="snake-mbr-") as tmp:
        code = _compile("mbr/src/lib.rs", "mbr.ld", tmp)
    if len(code) > MBR_MAX_BYTES:
        raise ValueError(
            f"MBR boot code is too large: {len(code)} > {MBR_MAX_BYTES} bytes"
        )
    if code.count(MBR_MAGIC) != 1:
        raise ValueError("MBR patch marker not found exactly once")
    if out_path:
        os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
        with open(out_path, "wb") as f:
            f.write(code)
    return code


def patch_mbr(code: bytes, bios_lba: int, bios_sectors: int) -> bytes:
    """Fill the stage 2 location into the MBR boot code."""
    if not (0 < bios_sectors <= 0xFFFF):
        raise ValueError(f"bad BIOS boot sector count: {bios_sectors}")
    idx = code.index(MBR_MAGIC)
    out = bytearray(code)
    struct.pack_into("<I", out, idx + MBR_LBA_OFFSET, bios_lba)
    struct.pack_into("<H", out, idx + MBR_SECTORS_OFFSET, bios_sectors)
    return bytes(out)


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Assemble the legacy-BIOS El Torito no-emulation boot image (stage 2) "
            "using the project-local rustc, rust-lld and rust-objcopy (no external "
            "assembler required). Output is padded to a 2048-byte CD sector."
        ),
    )
    parser.add_argument("out", metavar="out.img", help="output BIOS boot image path")
    args = parser.parse_args(argv)
    info = build_image(args.out)
    print(f"mkbios: {args.out} ({len(info)} bytes, no-emulation boot image)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
