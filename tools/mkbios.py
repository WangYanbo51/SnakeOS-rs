#!/usr/bin/env python3
"""Build the legacy-BIOS boot image (1.44 MiB floppy image, El Torito floppy emulation).

Layout (512-byte sectors):
  0        stage 1: 512-byte real-mode boot sector, linked at 0x7C00
  1..31    stage 2: VBE / E820 / ELF loader + long-mode trampoline, at 0x8000
  32..     kernel.elf (raw ELF64, read to 0x10000 by stage 2)

stage 1 and stage 2 are Rust `global_asm!` blocks (bios/stage1.rs,
bios/stage2.rs) assembled with the project-local rustc + rust-lld +
rust-objcopy, so no external assembler is required.

Usage: mkbios.py <kernel.elf> <out.img>
"""
import os
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIOS_DIR = os.path.join(ROOT, "bios")
SECTOR = 512
TOTAL_SECTORS = 2880            # 1.44 MiB
STAGE2_SECTORS = 31
KERNEL_LBA = 32
MAX_KERNEL_BYTES = (TOTAL_SECTORS - KERNEL_LBA) * SECTOR


def _tools():
    """Locate rustc, rust-lld and rust-objcopy inside the project toolchain."""
    tc_root = os.path.join(ROOT, ".toolchain", "rustup", "toolchains")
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


def _compile(src_name: str, ld_name: str, out_dir: str, externs=None) -> bytes:
    rustc, lld, objcopy = _tools()
    env = dict(os.environ)
    env["RUSTUP_HOME"] = os.path.join(ROOT, ".toolchain", "rustup")
    env["CARGO_HOME"] = os.path.join(ROOT, ".toolchain", "cargo")
    src = os.path.join(BIOS_DIR, src_name)
    ld = os.path.join(BIOS_DIR, ld_name)
    obj = os.path.join(out_dir, src_name + ".o")
    elf = os.path.join(out_dir, src_name + ".elf")
    raw = os.path.join(out_dir, src_name + ".bin")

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
        raise RuntimeError(f"assembling {src_name} failed:\n{r.stderr}")
    r = subprocess.run([lld, "-flavor", "gnu", "-T", ld, "-o", elf, obj],
                       env=env, capture_output=True, text=True)
    if r.returncode != 0:
        raise RuntimeError(f"linking {src_name} failed:\n{r.stderr}")
    r = subprocess.run([objcopy, "-O", "binary", elf, raw],
                       env=env, capture_output=True, text=True)
    if r.returncode != 0:
        raise RuntimeError(f"objcopy {src_name} failed:\n{r.stderr}")
    with open(raw, "rb") as f:
        return f.read()


def build_image(kernel_elf_path: str, out_path=None) -> bytes:
    """Assemble stage 1/2 and pack them with kernel.elf into a 1.44 MiB image."""
    with open(kernel_elf_path, "rb") as f:
        kernel = f.read()
    if len(kernel) > MAX_KERNEL_BYTES:
        raise ValueError(f"kernel.elf is too large for the BIOS image: {len(kernel)} > {MAX_KERNEL_BYTES}")

    with tempfile.TemporaryDirectory(prefix="snake-bios-") as tmp:
        # stage2's compile-time assertions compare its layout constants with
        # the real boot-abi definitions, so the ABI crate is built first.
        stage1 = _compile("stage1.rs", "stage1.ld", tmp)
        rustc, _, _ = _tools()
        env = dict(os.environ)
        env["RUSTUP_HOME"] = os.path.join(ROOT, ".toolchain", "rustup")
        env["CARGO_HOME"] = os.path.join(ROOT, ".toolchain", "cargo")
        abi_rlib = os.path.join(tmp, "libboot_abi.rlib")
        r = subprocess.run(
            [rustc, "--target", "x86_64-unknown-none", "--edition", "2021",
             "--crate-type", "rlib", "--crate-name", "boot_abi", "-O",
             "-o", abi_rlib, os.path.join(ROOT, "boot-abi", "src", "lib.rs")],
            env=env, capture_output=True, text=True,
        )
        if r.returncode != 0:
            raise RuntimeError(f"building boot-abi for stage2 failed://n{r.stderr}")
        stage2 = _compile("stage2.rs", "stage2.ld", tmp, {"boot_abi": abi_rlib})

    if len(stage1) != 512:
        raise ValueError(f"stage1 must be exactly 512 bytes, got {len(stage1)}")
    if len(stage2) > STAGE2_SECTORS * 512:
        raise ValueError(f"stage2 is too large: {len(stage2)} > {STAGE2_SECTORS * 512}")

    img = bytearray(TOTAL_SECTORS * SECTOR)
    img[0:SECTOR] = stage1
    img[SECTOR:SECTOR + len(stage2)] = stage2
    off = KERNEL_LBA * SECTOR
    img[off:off + len(kernel)] = kernel

    if out_path:
        os.makedirs(os.path.dirname(os.path.abspath(out_path)), exist_ok=True)
        with open(out_path, "wb") as f:
            f.write(img)
    return bytes(img)


def main():
    if len(sys.argv) < 3:
        sys.exit("usage: mkbios.py <kernel.elf> <out.img>")
    info = build_image(sys.argv[1], sys.argv[2])
    print(f"mkbios: {sys.argv[2]} ({len(info)} bytes, 1.44 MiB floppy image)")


if __name__ == "__main__":
    main()
