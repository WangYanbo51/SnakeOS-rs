#!/usr/bin/env python3
"""Build SnakeOS user-space program images and stage them for the data disk.

Two responsibilities:

* ``stub_elf()`` builds a deterministic placeholder ELF64 ``ET_EXEC`` image
  (static, non-PIE, one R-X ``PT_LOAD`` segment at ``USER_BASE``) and
  ``default_bin_files()`` exposes it as ``HELLO.ELF``. ``tools/mkfat.py``
  imports this so the FAT32 data volume carries ``/BIN/HELLO.ELF`` under an
  8.3 short name; ``scripts/check_fixtures.py`` verifies the volume and the
  ELF header/layout against ``src/user-abi/src/layout.rs``.
* ``build_user_workspace()`` (``--build``) compiles the user crates under
  ``src/user`` for ``x86_64-unknown-none`` with ``src/user/user.ld`` and stages
  USER_BINARIES in ``build/user`` after validation by the kernel ELF parser.
The default run (no ``--build``) writes ``build/user/HELLO.ELF`` and needs no
toolchain. Standard library only.

Usage: mkuser.py [--build] [--out DIR]
"""
import argparse
from contextlib import contextmanager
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
USER_BRK_LIMIT = 0x1000_0000
USER_STACK_GUARD_BASE = 0x7FFE_E000
USER_STACK_TOP = 0x7FFF_F000
MAX_USER_IMAGE = 16 * 1024 * 1024
MAX_USER_VM_PAGES = 2048

# ELF ABI note (layout.rs ABI_NOTE_NAME/ABI_NOTE_TYPE, lib.rs USER_ABI_VERSION;
# checked by scripts/check_fixtures.py).
USER_ABI_VERSION = 1
ABI_NOTE_NAME = b"SnakeOS\x00"
ABI_NOTE_TYPE = 1

PLACEHOLDER_NAME = "HELLO.ELF"
BIN_DIR_NAME = "BIN"

# x86-64 `jmp .` (EB FE): the placeholder parks the CPU in user mode until the
# loader/syscall layers exist (stages 7–8).
STUB_CODE = b"\xEB\xFE"

# (package, cargo output binary, staged /BIN name) for --build.
COREUTILS = sorted(name[:-3] for name in os.listdir(os.path.join(USER_DIR, "coreutils", "src", "bin"))
                   if name.endswith(".rs"))
SHELL_TOOLS = tuple(("snake-coreutils", name, name.upper() + ".ELF") for name in COREUTILS) + (
    ("snake-log", "logger", "LOGGER.ELF"),
    ("snake-log", "logd", "LOGD.ELF"),
)
TOOL_ELFS = tuple(elf for _, _, elf in SHELL_TOOLS)
USER_BINARIES = (
    *SHELL_TOOLS,
    ("snake-smoke", "tty", "TTY.ELF"),
    ("snake-smoke", "gfxtest", "GFXTEST.ELF"),
    ("snake-smoke", "rust-stress", "STRESS.ELF"),
    ("snake-smoke", "disk-hello", "DISK.ELF"),
    ("snake-smoke", "ipc-service", "IPCSVC.ELF"),
    ("snake-smoke", "exec-child", "EXEC.ELF"),
    ("snake-smoke", "rust-hello", "RUSTHEL.ELF"),
    ("snake-smoke", "rust-wait", "WAIT.ELF"),
    ("snake-smoke", "rust-fault", "RUSTBAD.ELF"),
    ("snake-init", "init", "INIT.ELF"),
    ("snake-init", "initd", "INITD.ELF"),
    ("snake-init", "login-init", "LOGIN.ELF"),
    ("snake-sh", "sh", "SH.ELF"),
    ("snake-game", "snake", "SNAKE.ELF"),

    ("snake-smoke", "myapp", "MYAPP.ELF"),
)


def abi_note() -> bytes:
    """The 24-byte SnakeOS ELF ABI note (see docs/abi/arch/x86_64.md)."""
    return (
        struct.pack("<III", len(ABI_NOTE_NAME), 4, ABI_NOTE_TYPE)
        + ABI_NOTE_NAME
        + struct.pack("<I", USER_ABI_VERSION)
    )


@contextmanager
def _checker_lock():
    # Cargo releases its build lock before running the example. Windows
    # forbids the next cargo run from replacing a still-running .exe.
    if os.name != "nt":
        yield
        return
    import msvcrt
    folder = os.path.join(ROOT, "build")
    os.makedirs(folder, exist_ok=True)
    with open(os.path.join(folder, "check_user_elf.lock"), "a+b") as lock:
        lock.seek(0)
        msvcrt.locking(lock.fileno(), msvcrt.LK_LOCK, 1)
        try:
            yield
        finally:
            msvcrt.locking(lock.fileno(), msvcrt.LK_UNLCK, 1)


def validate_user_elf(data: bytes, label: str = "user ELF") -> None:
    """Use the kernel parser directly. Cargo reuses the offline host build."""
    env = _toolchain_env()
    for key in ("RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_TARGET"):
        env.pop(key, None)
    with _checker_lock():
        check = subprocess.run(
            ["cargo", "run", "--quiet", "--locked", "--offline", "-p", "snake-logic",
             "--example", "check_user_elf"],
            cwd=ROOT, env=env, input=data, capture_output=True,
        )
    if check.returncode:
        reason = check.stderr.decode("utf-8", "replace").strip()
        raise ValueError(f"{label}: {reason or 'ELF validator failed'}")


def stub_elf(code: bytes = STUB_CODE) -> bytes:
    """Return a minimal static non-PIE ELF64 ET_EXEC image linked at USER_BASE."""
    if len(code) > min(MAX_USER_IMAGE, MAX_USER_VM_PAGES * PAGE_SIZE):
        raise ValueError("stub exceeds image budget")
    if not code:
        raise ValueError("stub code must not be empty")
    ehdr_size = 64
    phdr_size = 56
    phnum = 2  # PT_LOAD + PT_NOTE (SnakeOS ABI note)
    note = abi_note()
    note_off = ehdr_size + phnum * phdr_size
    code_off = PAGE_SIZE  # first page holds the ELF header, program headers and note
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
        phnum,          # e_phnum
        0,
        0,
        0,
    )
    load_phdr = struct.pack(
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
    note_phdr = struct.pack(
        "<IIQQQQQQ",
        4,              # PT_NOTE
        4,              # PF_R
        note_off,
        0,
        0,
        len(note),
        len(note),
        4,
    )
    img = bytearray(code_off + len(code))
    img[:ehdr_size] = ehdr
    img[ehdr_size:ehdr_size + phdr_size] = load_phdr
    img[ehdr_size + phdr_size:note_off] = note_phdr
    img[note_off:note_off + len(note)] = note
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
    """Compile and validate all user programs; returns staged paths."""
    exe = ".exe" if os.name == "nt" else ""
    cargo = os.path.join(ROOT, ".tools", "toolchain", "cargo", "bin", "cargo" + exe)
    if not os.path.isfile(cargo):
        raise RuntimeError(f"cargo not found in project toolchain: {cargo}")
    # The user workspace targets the same triple as the kernel and sits under
    # the repository's `.cargo/config.toml`; cargo would concatenate that
    # config's target codegen rustflags (`code-model=large`,
    # `relocation-model=static`, etc.; the kernel linker script itself is
    # emitted by snake-kernel's build.rs and is no longer in config).
    # RUSTFLAGS takes precedence over all config
    # rustflags, so the user link layout is pinned here (and checked by
    # `validate_user_elf` below).
    ld = os.path.abspath(USER_LD).replace("\\", "/")
    env = _toolchain_env()
    env.pop("CARGO_ENCODED_RUSTFLAGS", None)
    env["RUSTFLAGS"] = (
        "-C relocation-model=static -C code-model=small -C panic=abort "
        f"-C link-arg=-T{ld} -C link-arg=-z -C link-arg=max-page-size=4096"
    )
    r = subprocess.run(
        [cargo, "build", "--release", "--locked", "--offline", "--target", "x86_64-unknown-none",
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
        validate_user_elf(data, name)
        with open(dst, "wb") as f:
            f.write(data)
        staged.append((dst, len(data)))
    return staged


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Build and stage SnakeOS user-space ELFs. Always writes the "
            f"placeholder HELLO.ELF fixture into OUT (default {DEFAULT_OUT}); "
            "with --build also cross-compiles and ELF-validates the src/user crates."
        ),
    )
    parser.add_argument(
        "--build",
        action="store_true",
        help="cross-compile the src/user programs for x86_64-unknown-none and validate their ELFs",
    )
    parser.add_argument(
        "--out",
        metavar="DIR",
        default=DEFAULT_OUT,
        help=f"output directory for staged user ELFs (default: {DEFAULT_OUT})",
    )
    args = parser.parse_args(argv)
    path, size = write_placeholder(args.out)
    print(f"mkuser: {path} ({size} bytes, placeholder ELF64 ET_EXEC at {USER_BASE:#x})")
    if args.build:
        for dst, size in build_user_workspace(args.out):
            print(f"mkuser: {dst} ({size} bytes, built from src/user)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
