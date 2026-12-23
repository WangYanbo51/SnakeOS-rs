#!/usr/bin/env python3
"""Check that fixture constants shared between host tools and kernel selftests
did not drift apart (REVIEW P3-3).

Currently covers the FAT32 test volume: `tools/mkfat.py` builds the on-disk
volume used by the QEMU regression, while `src/kernel/src/fs/fat32/mod.rs`
holds the same label/file contents for the in-memory and disk self-tests.
Run from `scripts/check.ps1` before the QEMU chains.
"""

import ast
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
MKFAT = ROOT / "tools" / "mkfat.py"
FAT32_MOD = ROOT / "src" / "kernel" / "src" / "fs" / "fat32" / "mod.rs"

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


def main():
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
    if errors:
        for e in errors:
            print(f"[fixtures] mismatch: {e}")
        return 1
    print(f"[fixtures] ok: {len(checks)} FAT32 fixture constants match tools/mkfat.py")
    return 0


if __name__ == "__main__":
    sys.exit(main())
