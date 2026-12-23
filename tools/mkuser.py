#!/usr/bin/env python3
"""Build SnakeOS user-space program images and stage them for the data disk.

Stage 7.0 skeleton. Two responsibilities:

* ``stub_elf()`` builds a deterministic placeholder ELF64 ``ET_EXEC`` image
  (static, non-PIE, one R-X ``PT_LOAD`` segment at ``USER_BASE``) and
  ``default_bin_files()`` exposes it as ``HELLO.ELF``. ``tools/mkfat.py``
  imports this so the FAT32 data volume carries ``/BIN/HELLO.ELF`` under an
  8.3 short name; ``scripts/check_fixtures.py`` verifies the volume and the
  ELF header/layout against ``src/user-abi/src/layout.rs``.
* ``build_user_workspace()`` (``--build``) compiles the user crates under
  ``src/user`` (``libc``, ``init``, ``sh``, ``snake``) for
  ``x86_64-unknown-none`` with ``src/user/user.ld`` and stages them as
  ``/BIN/{INIT,SH,SNAKE}.ELF`` in ``build/user``. Stage 7d replaces the
  placeholder with these real programs as the default disk contents.

The default run (no ``--build``) writes ``build/user/HELLO.ELF`` and needs no
toolchain. Standard library only.

Usage: mkuser.py [--build] [--out DIR]
"""
import os
import struct
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
USER_DIR = os.path.join(ROOT, "src", "user")
USER_LD = os.path.join(USER_DIR, "user.ld")
DEFAULT_OUT = os.path.join(ROOT, "build", "user")
TARGET_DIR = os.path.join(ROOT, "build", "target-user")

# Must match src/user-abi/src/layout.rs (checked by scripts/check_fixtures.py).
USER_BASE = 0x40_0000
PAGE_SIZE = 4096

PLACEHOLDER_NAME = "HELLO.ELF"
BIN_DIR_NAME = "BIN"

# x86-64 `jmp .` (EB FE): the placeholder parks the CPU in user mode until the
# loader/syscall layers exist (stage 7c/7d).
STUB_CODE = b"\xEB\xFE"

# (package, cargo output binary, staged /BIN name) for --build.
USER_BINARIES = (
    ("snake-init", "init", "INIT.ELF"),
    ("snake-sh", "sh", "SH.ELF"),
    ("snake-game", "snake", "SNAKE.ELF"),
)


def stub_elf(code: bytes = STUB_CODE) -> bytes:
    """Return a minimal static non-PIE ELF64 ET_EXEC image linked at USER_BASE."""
    if not code:
        raise ValueError("stub code must not be empty")
    ehdr_size = 64
    phdr_size = 56
    code_off = PAGE_SIZE  # first page holds the ELF header + program header
    # The segment maps file offset `code_off` at `USER_BASE`, so the entry
    # point is USER_BASE itself (not USER_BASE + code_off).
    entry = USER_BASE
    ident = b"\x7fELF" + bytes([2, 1, 1, 0]) + bytes(8)  # 64-bit LSB, version 1
    ehdr = struct.pack(
        "<16sHHIQQQIHHHHHH",
        ident,
        2,              # ET_EXEC (non-PIE)
        62,             # EM_X86_64
        1,              # EV_CURRENT
        entry,
        ehdr_size,      # e_phoff
        0,              # e_shoff (no section headers)
        0,              # e_flags
        ehdr_size,
        phdr_size,
        1,              # e_phnum
        0,
        0,
        0,
    )
    phdr = struct.pack(
        "<IIQQQQQQ",
        1,              # PT_LOAD
        5,              # PF_R | PF_X (never W+X)
        code_off,
        USER_BASE,
        USER_BASE,
        len(code),
        len(code),
        PAGE_SIZE,
    )
    img = bytearray(code_off + len(code))
    img[:ehdr_size] = ehdr
    img[ehdr_size:ehdr_size + phdr_size] = phdr
    img[code_off:code_off + len(code)] = code
    return bytes(img)


def default_bin_files() -> dict:
    """Default `/BIN` fixture contents for the FAT32 data volume."""
    return {PLACEHOLDER_NAME: stub_elf()}


def write_placeholder(out_dir: str = DEFAULT_OUT) -> tuple:
    os.makedirs(out_dir, exist_ok=True)
    path = os.path.join(out_dir, PLACEHOLDER_NAME)
    data = stub_elf()
    with open(path, "wb") as f:
        f.write(data)
    return path, len(data)


def _toolchain_env() -> dict:
    env = dict(os.environ)
    env["RUSTUP_HOME"] = os.path.join(ROOT, ".tools", "toolchain", "rustup")
    env["CARGO_HOME"] = os.path.join(ROOT, ".tools", "toolchain", "cargo")
    cargo_bin = os.path.join(ROOT, ".tools", "toolchain", "cargo", "bin")
    env["PATH"] = cargo_bin + os.pathsep + env.get("PATH", "")
    return env


def build_user_workspace(out_dir: str = DEFAULT_OUT) -> list:
    """Compile src/user crates and stage INIT/SH/SNAKE.ELF; returns staged paths."""
    exe = ".exe" if os.name == "nt" else ""
    cargo = os.path.join(ROOT, ".tools", "toolchain", "cargo", "bin", "cargo" + exe)
    if not os.path.isfile(cargo):
        raise RuntimeError(f"cargo not found in project toolchain: {cargo}")
    ld = os.path.abspath(USER_LD).replace("\\", "/")
    env = _toolchain_env()
    env["RUSTFLAGS"] = (
        "-C relocation-model=static -C panic=abort "
        f"-C link-arg=-T{ld} -C link-arg=-z -C link-arg=max-page-size=4096"
    )
    r = subprocess.run(
        [cargo, "build", "--release", "--target", "x86_64-unknown-none",
         "--target-dir", TARGET_DIR],
        cwd=USER_DIR, env=env, capture_output=True, text=True,
    )
    if r.returncode != 0:
        raise RuntimeError(f"building src/user failed:\n{r.stderr}")
    rel = os.path.join(TARGET_DIR, "x86_64-unknown-none", "release")
    os.makedirs(out_dir, exist_ok=True)
    staged = []
    for _pkg, binary, name in USER_BINARIES:
        # Bare-metal target outputs are ELF files without a .exe suffix.
        src = os.path.join(rel, binary)
        if not os.path.isfile(src):
            raise RuntimeError(f"user binary not produced: {src}")
        dst = os.path.join(out_dir, name)
        with open(src, "rb") as f:
            data = f.read()
        with open(dst, "wb") as f:
            f.write(data)
        staged.append((dst, len(data)))
    return staged


def main(argv) -> int:
    out_dir = DEFAULT_OUT
    build = False
    args = list(argv[1:])
    while args:
        a = args.pop(0)
        if a == "--build":
            build = True
        elif a == "--out" and args:
            out_dir = args.pop(0)
        else:
            sys.exit("usage: mkuser.py [--build] [--out DIR]")
    path, size = write_placeholder(out_dir)
    print(f"mkuser: {path} ({size} bytes, placeholder ELF64 ET_EXEC at {USER_BASE:#x})")
    if build:
        for dst, size in build_user_workspace(out_dir):
            print(f"mkuser: {dst} ({size} bytes, built from src/user)")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
