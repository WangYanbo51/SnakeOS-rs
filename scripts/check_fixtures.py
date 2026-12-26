#!/usr/bin/env python3
"""Check that fixture constants shared between host tools and kernel selftests
did not drift apart (REVIEW P3-3).

Currently covers the FAT32 test volume: `tools/mkfat.py` builds the on-disk
volume used by the QEMU regression, while `src/kernel/src/fs/fat32/mod.rs`
holds the same label/file contents for the in-memory and disk self-tests.
Also covers the stage 7 user-program fixture: `tools/mkuser.py`'s layout
constants (`USER_BASE`, `PAGE_SIZE`, `USER_BRK_LIMIT`,
`USER_STACK_GUARD_BASE`, `USER_STACK_TOP`) and `src/user/user.ld` must agree
with `src/user-abi/src/layout.rs`, the ELF ABI note constants
(`USER_ABI_VERSION`, `ABI_NOTE_TYPE`, `ABI_NOTE_NAME`) must agree with the
crate, `user.ld` must emit the `PT_NOTE` note with `LONG(...)` values matching
those constants, the placeholder ELF must pass `mkuser.validate_user_elf`,
and the data volume must contain `/BIN/HELLO.ELF` byte-for-byte.
Run from `scripts/check.ps1` before the QEMU chains.

`--root PATH` runs the checks against another checkout (used by `--selftest`);
`--selftest` copies the fixture inputs to a temporary directory, injects
known corruptions and asserts that the guard rejects each one.
"""

import argparse
import ast
import pathlib
import re
import shutil
import struct
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
MKFAT = ROOT / "tools" / "mkfat.py"
FAT32_MOD = ROOT / "src" / "kernel" / "src" / "fs" / "fat32" / "mod.rs"
USER_ABI_LAYOUT = ROOT / "src" / "user-abi" / "src" / "layout.rs"
USER_ABI_LIB = ROOT / "src" / "user-abi" / "src" / "lib.rs"
USER_LD = ROOT / "src" / "user" / "user.ld"
BOOT_ABI_LIB = ROOT / "src" / "boot-abi" / "src" / "lib.rs"
INITRAMFS_MOD = ROOT / "src" / "logic" / "src" / "initramfs.rs"
MKINITRAMFS = ROOT / "tools" / "mkinitramfs.py"

sys.path.insert(0, str(ROOT / "tools"))
import mkfat  # noqa: E402
import mkuser  # noqa: E402
import mkinitramfs  # noqa: E402


def set_root(root):
    """Point the fixture inputs at another checkout (see `--root`)."""
    global ROOT, MKFAT, FAT32_MOD, USER_ABI_LAYOUT, USER_ABI_LIB, USER_LD
    global BOOT_ABI_LIB, INITRAMFS_MOD, MKINITRAMFS
    ROOT = root
    MKFAT = ROOT / "tools" / "mkfat.py"
    FAT32_MOD = ROOT / "src" / "kernel" / "src" / "fs" / "fat32" / "mod.rs"
    USER_ABI_LAYOUT = ROOT / "src" / "user-abi" / "src" / "layout.rs"
    USER_ABI_LIB = ROOT / "src" / "user-abi" / "src" / "lib.rs"
    USER_LD = ROOT / "src" / "user" / "user.ld"
    BOOT_ABI_LIB = ROOT / "src" / "boot-abi" / "src" / "lib.rs"
    INITRAMFS_MOD = ROOT / "src" / "logic" / "src" / "initramfs.rs"
    MKINITRAMFS = ROOT / "tools" / "mkinitramfs.py"


PY_NAMES = {"FAT32_LABEL", "FAT32_HELLO", "FAT32_README"}


def py_constants(path, names):
    tree = ast.parse(path.read_text(encoding="utf-8"))
    out = {}
    for node in tree.body:
        if isinstance(node, ast.Assign) and len(node.targets) == 1:
            target = node.targets[0]
            if isinstance(target, ast.Name) and target.id in names:
                out[target.id] = ast.literal_eval(node.value)
    return out


def rust_bytes_const(path, name):
    text = path.read_text(encoding="utf-8")
    m = re.search(rf'pub const {name}: &\[u8(?:; \d+)?\] = b"((?:[^"\\]|\\.)*)";', text)
    if not m:
        raise KeyError(f"Rust const {name} not found in {path}")
    raw = m.group(1)
    # Decode the handful of escapes used in fixture strings.
    out = bytearray()
    i = 0
    while i < len(raw):
        ch = raw[i]
        if ch != "\\":
            out.extend(ch.encode("utf-8"))
            i += 1
            continue
        esc = raw[i + 1]
        table = {"n": 0x0A, "r": 0x0D, "t": 0x09, "0": 0x00, "\\": 0x5C, '"': 0x22}
        if esc in table:
            out.append(table[esc])
            i += 2
        elif esc == "x":
            out.append(int(raw[i + 2 : i + 4], 16))
            i += 4
        else:
            raise ValueError(f"unsupported escape \\{esc} in {name}")
    return bytes(out)


def rust_str_const(path, name):
    text = path.read_text(encoding="utf-8")
    m = re.search(rf'pub const {name}: &str = "((?:[^"\\]|\\.)*)";', text)
    if not m:
        raise KeyError(f"Rust const {name} not found in {path}")
    return m.group(1)


def rust_u64_const(path, name):
    text = path.read_text(encoding="utf-8")
    m = re.search(rf"pub const {name}: u64 = ([^;]+);", text)
    if not m:
        raise KeyError(f"Rust const {name} not found in {path}")
    expr = m.group(1).strip()
    if not re.fullmatch(r"[0-9A-Fa-fxXoObB_+\-*/()<>|&\s]+", expr):
        raise ValueError(f"unsupported u64 expression for {name}: {expr!r}")
    return int(eval(expr, {"__builtins__": {}}, {}))


def rust_int_const(path, name):
    text = path.read_text(encoding="utf-8")
    m = re.search(rf"pub const {name}: (?:u8|u16|u32|u64|usize) = (0x[0-9A-Fa-f_]+|[0-9_]+);", text)
    if not m:
        raise KeyError(f"Rust const {name} not found in {path}")
    return int(m.group(1).replace("_", ""), 0)


def rust_byte_array_const(path, name):
    text = path.read_text(encoding="utf-8")
    m = re.search(rf'pub const {name}: \[u8; \d+\] = \*b"((?:[^"\\]|\\.)*)";', text)
    if not m:
        raise KeyError(f"Rust const {name} not found in {path}")
    raw = m.group(1)
    out = bytearray()
    i = 0
    while i < len(raw):
        ch = raw[i]
        if ch != "\\":
            out.extend(ch.encode("utf-8"))
            i += 1
            continue
        esc = raw[i + 1]
        table = {"n": 0x0A, "r": 0x0D, "t": 0x09, "0": 0x00, "\\": 0x5C, '"': 0x22}
        if esc in table:
            out.append(table[esc])
            i += 2
        else:
            raise ValueError(f"unsupported escape \\{esc} in {name}")
    return bytes(out)


def fat32_read_file(img, parts):
    """Read `parts` (list of 8.3 names) from a FAT32 volume image, or None."""
    bps = struct.unpack_from("<H", img, 0x0B)[0]
    spc = img[0x0D]
    reserved = struct.unpack_from("<H", img, 0x0E)[0]
    num_fats = img[0x10]
    fat_sectors = struct.unpack_from("<I", img, 0x24)[0]
    root_cluster = struct.unpack_from("<I", img, 0x2C)[0]
    cluster_bytes = bps * spc
    data_start = (reserved + num_fats * fat_sectors) * bps

    def next_cluster(c):
        return struct.unpack_from("<I", img, reserved * bps + c * 4)[0] & 0x0FFFFFFF

    def read_chain(first, size=None):
        out = bytearray()
        c = first
        while 2 <= c < 0x0FFFFFF8:
            off = data_start + (c - 2) * cluster_bytes
            out += img[off:off + cluster_bytes]
            c = next_cluster(c)
        return bytes(out if size is None else out[:size])

    def find_entry(dir_cluster, base, ext):
        data = read_chain(dir_cluster)
        for off in range(0, len(data) - 31, 32):
            e = data[off:off + 32]
            if e[0] == 0x00:
                break
            if e[0] == 0xE5 or e[11] == 0x0F or (e[11] & 0x08):
                continue
            if bytes(e[0:8]) == base and bytes(e[8:11]) == ext:
                cluster = (struct.unpack_from("<H", e, 20)[0] << 16) | struct.unpack_from("<H", e, 26)[0]
                size = struct.unpack_from("<I", e, 28)[0]
                return cluster, size, e[11]
        return None

    cur = root_cluster
    for i, part in enumerate(parts):
        base, ext = mkfat.name83(part)
        hit = find_entry(cur, base, ext)
        if hit is None:
            return None
        cluster, size, attr = hit
        if i == len(parts) - 1:
            return read_chain(cluster, size) if size else b""
        if not (attr & 0x10):
            return None
        cur = cluster
    return None


def check_user_fixture(errors):
    """Verify the stage 7 placeholder ELF, its ABI layout, user.ld and /BIN."""
    try:
        user_base = rust_u64_const(USER_ABI_LAYOUT, "USER_BASE")
        page_size = rust_u64_const(USER_ABI_LAYOUT, "PAGE_SIZE")
        brk_limit = rust_u64_const(USER_ABI_LAYOUT, "USER_BRK_LIMIT")
        guard_base = rust_u64_const(USER_ABI_LAYOUT, "USER_STACK_GUARD_BASE")
        stack_top = rust_u64_const(USER_ABI_LAYOUT, "USER_STACK_TOP")
        max_image = rust_u64_const(USER_ABI_LAYOUT, "MAX_USER_IMAGE")
        max_vm_pages = rust_u64_const(USER_ABI_LAYOUT, "MAX_USER_VM_PAGES")
    except Exception as exc:  # noqa: BLE001
        errors.append(f"user fixture: {exc}")
        return 0
    checks = 0
    for name, rust_val, py_val in (
        ("USER_BASE", user_base, mkuser.USER_BASE),
        ("PAGE_SIZE", page_size, mkuser.PAGE_SIZE),
        ("USER_BRK_LIMIT", brk_limit, mkuser.USER_BRK_LIMIT),
        ("USER_STACK_GUARD_BASE", guard_base, mkuser.USER_STACK_GUARD_BASE),
        ("USER_STACK_TOP", stack_top, mkuser.USER_STACK_TOP),
        ("MAX_USER_IMAGE", max_image, mkuser.MAX_USER_IMAGE),
        ("MAX_USER_VM_PAGES", max_vm_pages, mkuser.MAX_USER_VM_PAGES),
    ):
        checks += 1
        if rust_val != py_val:
            errors.append(f"{name}: layout.rs={rust_val:#x} tools/mkuser.py={py_val:#x}")

    # ELF ABI note constants: crate (layout.rs/lib.rs) vs tools/mkuser.py.
    try:
        abi_version = rust_int_const(USER_ABI_LIB, "USER_ABI_VERSION")
        note_type = rust_int_const(USER_ABI_LAYOUT, "ABI_NOTE_TYPE")
        note_name = rust_byte_array_const(USER_ABI_LAYOUT, "ABI_NOTE_NAME")
    except Exception as exc:  # noqa: BLE001
        errors.append(f"user fixture: {exc}")
        return checks
    for name, rust_val, py_val in (
        ("USER_ABI_VERSION", abi_version, mkuser.USER_ABI_VERSION),
        ("ABI_NOTE_TYPE", note_type, mkuser.ABI_NOTE_TYPE),
        ("ABI_NOTE_NAME", note_name, mkuser.ABI_NOTE_NAME),
    ):
        checks += 1
        if rust_val != py_val:
            errors.append(f"{name}: crate={rust_val!r} tools/mkuser.py={py_val!r}")

    # user.ld must link the real user programs at the same base as the ABI
    # (the stub and the built ELFs are both validated against USER_BASE).
    ld_text = USER_LD.read_text(encoding="utf-8")
    m = re.search(r"^\s*\.\s*=\s*(0x[0-9A-Fa-f]+)\s*;", ld_text, re.MULTILINE)
    checks += 1
    if not m or int(m.group(1), 16) != user_base:
        got = m.group(1) if m else "missing"
        errors.append(f"src/user/user.ld: . = {got}, expected {user_base:#x}")
    checks += 1
    if not re.search(r"^\s*ENTRY\s*\(\s*_start\s*\)", ld_text, re.MULTILINE):
        errors.append("src/user/user.ld: ENTRY(_start) missing")
    checks += 1
    if not re.search(r"^\s*note\s+PT_NOTE\b", ld_text, re.MULTILINE) or ".note.snakeos.abi" not in ld_text:
        errors.append("src/user/user.ld: PT_NOTE phdr or .note.snakeos.abi section missing")
    # The ABI note LONG(...) values in user.ld must match the crate/mkuser
    # constants (namesz=len(name), descsz=4, type, padded name words,
    # desc=version). Nothing is hard-coded: namesz and the name word count
    # are derived from the crate constant.
    checks += 1
    note_m = re.search(r"\.note\.snakeos\.abi\s*:\s*\{(.*?)\}", ld_text, re.S)
    note_body = re.sub(r"/\*.*?\*/", "", note_m.group(1), flags=re.S) if note_m else ""
    longs = [int(tok, 0) for tok in re.findall(r"LONG\(\s*(0x[0-9A-Fa-f]+|\d+)\s*\)", note_body)]
    padded = note_name + b"\x00" * ((4 - len(note_name) % 4) % 4)
    expected_longs = [
        len(padded), 4, note_type,
        *struct.unpack(f"<{len(padded) // 4}I", padded),
        abi_version,
    ]
    if longs != expected_longs:
        errors.append(
            "src/user/user.ld: .note.snakeos.abi LONG values "
            f"{[hex(v) for v in longs]} != expected {[hex(v) for v in expected_longs]}"
        )

    elf = mkuser.stub_elf()
    checks += 1
    try:
        mkuser.validate_user_elf(elf, "mkuser stub")
    except ValueError as exc:
        errors.append(str(exc))

    vol, _clusters = mkfat.build_fat32_volume_bytes(2048, mkfat.FAT32_SPC)
    checks += 1
    if fat32_read_file(vol, [mkuser.BIN_DIR_NAME, mkuser.PLACEHOLDER_NAME]) != elf:
        errors.append("FAT32 data volume: /BIN/HELLO.ELF missing or differs from mkuser.stub_elf()")
    checks += 1
    if fat32_read_file(vol, ["HELLO.TXT"]) != mkfat.FAT32_HELLO:
        errors.append("FAT32 data volume: HELLO.TXT missing or changed")
    return checks


def check_initramfs_fixture(errors):
    """Verify initramfs size/hello constants agree with Python and roundtrip cleanly."""
    checks = 0
    try:
        max_size = rust_u64_const(BOOT_ABI_LIB, "INITRD_MAX_SIZE")
        hello = rust_bytes_const(INITRAMFS_MOD, "INITRD_HELLO")
    except Exception as exc:  # noqa: BLE001
        errors.append(f"initramfs fixture: {exc}")
        return 0
    checks += 1
    if max_size != mkinitramfs.MAX_SIZE:
        errors.append(f"INITRD_MAX_SIZE: boot-abi={max_size} tools/mkinitramfs.py={mkinitramfs.MAX_SIZE}")
    checks += 1
    if hello != mkinitramfs.INITRAMFS_HELLO:
        errors.append("INITRD_HELLO: initramfs.rs differs from tools/mkinitramfs.py")
    checks += 1
    blob = mkinitramfs.build({"HELLO.TXT": hello, "BIN/APP.ELF": b"\x7fELFfixture"})
    if mkinitramfs.parse(blob).get("HELLO.TXT") != hello:
        errors.append("initramfs fixture: mkinitramfs roundtrip lost HELLO.TXT")
    try:
        # Selftest rejects truncated, bad-magic, non-hex, unsafe and dirty-tail cases.
        src = MKINITRAMFS.read_text(encoding="utf-8")
        namespace = {"__file__": str(MKINITRAMFS), "__name__": "mkinitramfs_selftest"}
        exec(compile(src, str(MKINITRAMFS), "exec"), namespace)  # noqa: S102 - repo-owned tool
        namespace["selftest"]()
        checks += 1
    except Exception as exc:  # noqa: BLE001
        errors.append(f"initramfs packer selftest failed: {exc}")
    return checks


SELFTEST_FILES = (
    "tools/mkfat.py",
    "tools/mkuser.py",
    "tools/mkinitramfs.py",
    "src/boot-abi/src/lib.rs",
    "src/logic/src/initramfs.rs",
    "src/kernel/src/fs/fat32/mod.rs",
    "src/user-abi/src/layout.rs",
    "src/user-abi/src/lib.rs",
    "src/user/user.ld",
)


def mutate_user_ld_desc(root):
    """Change the ABI note descriptor in user.ld (last LONG of the note)."""
    path = root / "src" / "user" / "user.ld"
    text = path.read_text(encoding="utf-8")
    m = re.search(r"(\.note\.snakeos\.abi\s*:\s*\{)(.*?)(\})", text, re.S)
    body = m.group(2)
    last = list(re.finditer(r"LONG\(\s*(?:0x[0-9A-Fa-f]+|\d+)\s*\)", body))[-1]
    body = body[:last.start()] + "LONG(0x7FFFFFFF)" + body[last.end():]
    path.write_text(text[:m.start(2)] + body + text[m.end(2):], encoding="utf-8")


SELFTEST_CASES = (
    ("user.ld ABI note descriptor", mutate_user_ld_desc, ".note.snakeos.abi LONG values"),
)


def selftest():
    """Negative self-test: corrupt a temporary copy and expect rejection."""
    script = pathlib.Path(__file__).resolve()
    repo = pathlib.Path(__file__).resolve().parent.parent

    def copy_inputs(dst):
        for rel in SELFTEST_FILES:
            target = dst / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(repo / rel, target)

    def run_guard(root):
        return subprocess.run(
            [sys.executable, str(script), "--root", str(root)],
            capture_output=True, text=True, encoding="utf-8", errors="replace",
        )

    with tempfile.TemporaryDirectory() as tmp:
        tmp = pathlib.Path(tmp)
        base = tmp / "base"
        copy_inputs(base)
        res = run_guard(base)
        if res.returncode != 0:
            print(f"[fixtures] selftest FAIL: baseline copy must pass (exit {res.returncode}):")
            print(res.stdout + res.stderr)
            return 1
        for idx, (label, mutate, expected) in enumerate(SELFTEST_CASES):
            case = tmp / f"case{idx}"
            copy_inputs(case)
            mutate(case)
            res = run_guard(case)
            output = res.stdout + res.stderr
            if res.returncode == 0 or expected not in output:
                print(
                    f"[fixtures] selftest FAIL: `{label}` was not rejected with "
                    f"{expected!r} (exit {res.returncode}):"
                )
                print(output)
                return 1
    print(f"[fixtures] selftest ok: baseline passes, {len(SELFTEST_CASES)} negative case(s) rejected")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=(
            "Check that fixture constants shared between host tools (mkfat.py, "
            "mkuser.py, mkinitramfs.py), user.ld and kernel selftests agree. "
            "Run from scripts/check.ps1 before the QEMU chains."
        ),
        epilog="Exit code: 0 = ok, 1 = mismatch (or selftest failure).",
    )
    parser.add_argument(
        "--root",
        metavar="PATH",
        default=None,
        help=f"repository root to check (default: this checkout, {ROOT})",
    )
    parser.add_argument(
        "--selftest",
        action="store_true",
        help="copy fixture inputs to a temp dir and verify injected corruptions are rejected",
    )
    args = parser.parse_args(argv)
    if args.root:
        set_root(pathlib.Path(args.root).resolve())
    if args.selftest:
        return selftest()
    errors = []
    try:
        py = py_constants(MKFAT, PY_NAMES)
        for key in sorted(PY_NAMES):
            if key not in py:
                errors.append(f"tools/mkfat.py: missing constant {key}")
        checks = [
            ("HELLO_CONTENT", rust_bytes_const(FAT32_MOD, "HELLO_CONTENT"), py.get("FAT32_HELLO")),
            ("README_CONTENT", rust_bytes_const(FAT32_MOD, "README_CONTENT"), py.get("FAT32_README")),
            ("VOLUME_LABEL_11", rust_bytes_const(FAT32_MOD, "VOLUME_LABEL_11"), py.get("FAT32_LABEL")),
            (
                "VOLUME_LABEL",
                rust_str_const(FAT32_MOD, "VOLUME_LABEL").encode("utf-8"),
                (py.get("FAT32_LABEL") or b"").rstrip(b" "),
            ),
        ]
    except Exception as exc:  # noqa: BLE001 - report any parse failure clearly
        print(f"[fixtures] FAIL: {exc}")
        return 1

    for name, rust_val, py_val in checks:
        if rust_val != py_val:
            errors.append(f"{name}: kernel={rust_val!r} tools/mkfat.py={py_val!r}")
    user_checks = check_user_fixture(errors)
    initramfs_checks = check_initramfs_fixture(errors)
    if errors:
        for e in errors:
            print(f"[fixtures] mismatch: {e}")
        return 1
    print(
        f"[fixtures] ok: {len(checks)} FAT32 fixture constants match tools/mkfat.py, "
        f"{user_checks} user fixture checks (mkuser stub + /BIN/HELLO.ELF), "
        f"{initramfs_checks} initramfs fixture checks"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
