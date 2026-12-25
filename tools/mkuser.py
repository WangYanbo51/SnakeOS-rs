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
  ``src/user`` (``libc``, ``smoke``, ``init``, ``sh``, ``snake``) for
  ``x86_64-unknown-none`` with ``src/user/user.ld`` and stages them as
  ``{RUSTHEL,RUSTBAD,WAIT,DISK,INIT,SH,SNAKE}.ELF`` in ``build/user``. Every produced image (and
  the placeholder) is checked by ``validate_user_elf()``: ELF64 ``ET_EXEC``
  for x86-64, entry inside ``[USER_BASE, USER_BRK_LIMIT)`` in an executable
  segment, every ``PT_LOAD`` page-aligned, in-window, never W+X and not
  overlapping another segment, total ``PT_LOAD`` ``p_filesz`` within
  ``MAX_USER_IMAGE`` and page-rounded ``p_memsz`` sum within ``MAX_USER_VM_PAGES``,
  plus exactly one ``PT_NOTE`` SnakeOS ABI note
  (name ``"SnakeOS\\0"``, type ``ABI_NOTE_TYPE``, descriptor
  ``USER_ABI_VERSION``). Use run-qemu.py --user-elf to supply a staged
  program on a temporary disk without changing the default fixture.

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
USER_BINARIES = (
    ("snake-smoke", "disk-hello", "DISK.ELF"),
    ("snake-smoke", "rust-hello", "RUSTHEL.ELF"),
    ("snake-smoke", "rust-wait", "WAIT.ELF"),
    ("snake-smoke", "rust-fault", "RUSTBAD.ELF"),
    ("snake-init", "init", "INIT.ELF"),
    ("snake-sh", "sh", "SH.ELF"),
    ("snake-game", "snake", "SNAKE.ELF"),
)


def abi_note() -> bytes:
    """The 24-byte SnakeOS ELF ABI note (see docs/abi/arch/x86_64.md)."""
    return (
        struct.pack("<III", len(ABI_NOTE_NAME), 4, ABI_NOTE_TYPE)
        + ABI_NOTE_NAME
        + struct.pack("<I", USER_ABI_VERSION)
    )


def validate_user_elf(data: bytes, label: str = "user ELF") -> None:
    """Validate a user image against the ABI layout (C-USER-1).

    Checks ELF64 little-endian `ET_EXEC` for x86-64, an entry point inside
    `[USER_BASE, USER_BRK_LIMIT)` that lies in an executable `PT_LOAD`, every
    `PT_LOAD` page-aligned, page-congruent, inside the image window, never
    writable and executable at once, no two segments sharing a page, and
    within `MAX_USER_IMAGE` (file bytes) and `MAX_USER_VM_PAGES` (mapped memory
    pages), and carries exactly one `PT_NOTE` SnakeOS ABI note whose name/type
    match and whose descriptor equals `USER_ABI_VERSION`. Raises ``ValueError``
    on the first
    violation.
    """
    if len(data) < 64:
        raise ValueError(f"{label}: too small for an ELF64 header")
    if data[:4] != b"\x7fELF" or data[4] != 2 or data[5] != 1:
        raise ValueError(f"{label}: not an ELF64 little-endian image")
    (e_type, e_machine, _ver, e_entry, e_phoff, _shoff, _flags,
     e_ehsize, e_phentsize, e_phnum) = struct.unpack_from("<HHIQQQIHHH", data, 16)
    if e_type != 2:
        raise ValueError(f"{label}: not ET_EXEC (e_type={e_type})")
    if e_machine != 62:
        raise ValueError(f"{label}: not x86-64 (e_machine={e_machine})")
    if e_ehsize != 64 or e_phentsize != 56 or e_phnum == 0:
        raise ValueError(
            f"{label}: bad ELF header sizes (ehsize={e_ehsize} "
            f"phentsize={e_phentsize} phnum={e_phnum})"
        )
    if e_phoff + e_phnum * e_phentsize > len(data):
        raise ValueError(f"{label}: program header table out of bounds")
    if not (USER_BASE <= e_entry < USER_BRK_LIMIT):
        raise ValueError(
            f"{label}: entry {e_entry:#x} outside [USER_BASE, USER_BRK_LIMIT)"
        )
    segments = []
    total_filesz = 0
    total_mem_pages = 0
    notes = []
    entry_exec = False
    for i in range(e_phnum):
        off = e_phoff + i * e_phentsize
        (p_type, p_flags, p_offset, p_vaddr, _p_paddr, p_filesz, p_memsz,
         p_align) = struct.unpack_from("<IIQQQQQQ", data, off)
        if p_type == 4:  # PT_NOTE
            if p_filesz == 0 or p_offset + p_filesz > len(data):
                raise ValueError(f"{label}: PT_NOTE[{i}] file range out of bounds")
            if p_align not in (0, 1, 4, 8):
                raise ValueError(f"{label}: PT_NOTE[{i}] p_align {p_align:#x} invalid")
            notes.append((i, data[p_offset:p_offset + p_filesz]))
            continue
        if p_type != 1:  # PT_LOAD
            continue
        if p_flags & ~7:
            raise ValueError(f"{label}: PT_LOAD[{i}] has unknown flags {p_flags:#x}")
        if (p_flags & 3) == 3:
            raise ValueError(f"{label}: PT_LOAD[{i}] is writable and executable (W+X)")
        if p_align != PAGE_SIZE:
            raise ValueError(f"{label}: PT_LOAD[{i}] p_align {p_align:#x} != {PAGE_SIZE:#x}")
        if p_memsz == 0:
            raise ValueError(f"{label}: PT_LOAD[{i}] has p_memsz 0")
        if p_filesz > p_memsz:
            raise ValueError(f"{label}: PT_LOAD[{i}] p_filesz > p_memsz")
        if p_offset % PAGE_SIZE != p_vaddr % PAGE_SIZE:
            raise ValueError(f"{label}: PT_LOAD[{i}] offset/vaddr not page-congruent")
        if p_offset + p_filesz > len(data):
            raise ValueError(f"{label}: PT_LOAD[{i}] file range out of bounds")
        end = p_vaddr + p_memsz
        if p_vaddr < USER_BASE or end > USER_BRK_LIMIT:
            raise ValueError(
                f"{label}: PT_LOAD[{i}] [{p_vaddr:#x}, {end:#x}) outside "
                f"[USER_BASE, USER_BRK_LIMIT)"
            )
        if end > USER_STACK_GUARD_BASE:
            raise ValueError(f"{label}: PT_LOAD[{i}] reaches the stack guard region")
        lo = p_vaddr & ~(PAGE_SIZE - 1)
        hi = (end + PAGE_SIZE - 1) & ~(PAGE_SIZE - 1)
        for lo2, hi2, j in segments:
            if lo < hi2 and lo2 < hi:
                raise ValueError(f"{label}: PT_LOAD[{i}] pages overlap PT_LOAD[{j}]")
        segments.append((lo, hi, i))
        total_filesz += p_filesz
        total_mem_pages += (p_memsz + PAGE_SIZE - 1) // PAGE_SIZE
        if p_vaddr <= e_entry < end and (p_flags & 1):  # PF_X
            entry_exec = True
    if not segments:
        raise ValueError(f"{label}: no PT_LOAD segments")
    if total_filesz > MAX_USER_IMAGE:
        raise ValueError(
            f"{label}: PT_LOAD p_filesz sum {total_filesz:#x} exceeds "
            f"MAX_USER_IMAGE {MAX_USER_IMAGE:#x}"
        )
    if total_mem_pages > MAX_USER_VM_PAGES:
        raise ValueError(
            f"{label}: PT_LOAD p_memsz page sum {total_mem_pages} pages exceeds "
            f"MAX_USER_VM_PAGES {MAX_USER_VM_PAGES}"
        )
    if not entry_exec:
        raise ValueError(f"{label}: entry {e_entry:#x} is not in an executable PT_LOAD")
    # Exactly one SnakeOS ABI note across all PT_NOTE segments; any other
    # notes (for example toolchain `.note.gnu.build-id`/`.note.gnu.property`)
    # are ignored. All note headers/bodies are still bounds-checked.
    abi_notes = []
    for i, blob in notes:
        pos = 0
        while pos < len(blob):
            if pos + 12 > len(blob):
                raise ValueError(f"{label}: PT_NOTE[{i}] truncated note header")
            namesz, descsz, ntype = struct.unpack_from("<III", blob, pos)
            pos += 12
            name_end = pos + namesz
            desc_start = (name_end + 3) & ~3
            desc_end = desc_start + descsz
            if desc_start > len(blob) or desc_end > len(blob):
                raise ValueError(f"{label}: PT_NOTE[{i}] note body out of bounds")
            if blob[pos:name_end] == ABI_NOTE_NAME and ntype == ABI_NOTE_TYPE:
                abi_notes.append((i, blob[desc_start:desc_end]))
            pos = (desc_end + 3) & ~3
    if len(abi_notes) != 1:
        raise ValueError(
            f"{label}: expected exactly one SnakeOS ABI note "
            f"(name={ABI_NOTE_NAME!r}, type={ABI_NOTE_TYPE}), found {len(abi_notes)}"
        )
    _i, desc = abi_notes[0]
    if len(desc) != 4:
        raise ValueError(f"{label}: ABI note descriptor size {len(desc)} != 4")
    version = struct.unpack("<I", desc)[0]
    if version != USER_ABI_VERSION:
        raise ValueError(
            f"{label}: ABI note version {version} != USER_ABI_VERSION {USER_ABI_VERSION}"
        )


def stub_elf(code: bytes = STUB_CODE) -> bytes:
    """Return a minimal static non-PIE ELF64 ET_EXEC image linked at USER_BASE."""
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
    data = bytes(img)
    validate_user_elf(data, "mkuser stub")
    return data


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
