#!/usr/bin/env python3
"""Build the legacy-BIOS boot image (El Torito no-emulation boot image).

The image holds only stage 2: a real-mode / 32-bit / 64-bit trampoline linked
at 0x8000 that reads the kernel from the ISO-9660 volume (see
bios/stage2.rs). The El Torito no-emulation entry loads it at load segment
0x0800 (linear 0x8000); the image is padded to a 2048-byte CD sector boundary
and the catalog's sector count is its length in 512-byte units.

stage 2 is a Rust `global_asm!` block (bios/stage2.rs) assembled with the
project-local rustc + rust-lld + rust-objcopy, so no external assembler is
required. `bios/stage1.rs` (the 512-byte CHS boot sector) is kept for a future
hybrid USB image; the ISO boot path no longer uses it.

Usage: mkbios.py <out.img>
"""
import os
import subprocess
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIOS_DIR = os.path.join(ROOT, "bios")
SECTOR = 512
ALIGN = 2048                    # CD sector size / no-emulation alignment
STAGE2_BASE = 0x8000
STAGE2_MAX_BYTES = 0x18000 - STAGE2_BASE   # program headers are copied to 0x18000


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


def build_image(out_path=None) -> bytes:
    """Assemble stage 2 into the El Torito no-emulation boot image."""
    with tempfile.TemporaryDirectory(prefix="snake-bios-") as tmp:
        # stage2's compile-time assertions compare its layout constants with
        # the real boot-abi definitions, so the ABI crate is built first.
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
            raise RuntimeError(f"building boot-abi for stage2 failed:\n{r.stderr}")
        stage2 = _compile("stage2.rs", "stage2.ld", tmp, {"boot_abi": abi_rlib})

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


def main():
    if len(sys.argv) < 2:
        sys.exit("usage: mkbios.py <out.img>")
    info = build_image(sys.argv[1])
    print(f"mkbios: {sys.argv[1]} ({len(info)} bytes, no-emulation boot image)")


if __name__ == "__main__":
    main()
