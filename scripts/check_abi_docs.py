#!/usr/bin/env python3
"""Guard `docs/abi/` against `src/user-abi` (stage 7.0.3).

Every number in the auditable ABI document set must be the number frozen in
the `snake-user-abi` crate, and every ABI constant must be documented:

* every `SYS_*` number/name/stability in `docs/abi/syscalls.md` matches
  `syscall.rs` constants, `syscall_name()` and `syscall_stability()`;
* every errno named in the syscall table's error column exists in
  `errno::ALL`;
* every constant in `errno.rs` (`ALL`), `types.rs`, `layout.rs`, `status.rs`
  and `USER_ABI_VERSION` appears in a `| `NAME` | value |` table row with the
  exact value;
* every cross-boundary struct in `types.rs` has a layout section whose size,
  alignment and field offsets match the `size_of`/`align_of`/`offset_of!`
  assertions, with contiguous fields (no implicit padding).

Run from `scripts/check.ps1` right after `scripts/check_fixtures.py`.
"""

import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
ABI_SRC = ROOT / "src" / "user-abi" / "src"
ABI_DOC = ROOT / "docs" / "abi"

IDENT = re.compile(r"(?<![0-9A-Za-z_])[A-Za-z_][A-Za-z0-9_]*")
CONST_RE = re.compile(
    r"pub const ([A-Z][A-Z0-9_]*): (?:u64|u32|usize|i32|Errno) = ([^;]+);"
)
ALLOWED_EXPR = re.compile(r"[0-9a-fA-FxXoO+\-*/()<>|& ]+")


def parse_int(tok: str) -> int:
    tok = tok.strip().strip("`").strip().replace("_", "")
    if tok.lower().startswith("0x"):
        return int(tok, 16)
    if tok.lower().startswith("0o"):
        return int(tok, 8)
    return int(tok, 10)


def eval_rust_int(expr: str, env: dict) -> int:
    """Evaluate a simple const expression (literals, `* + - << |`, names)."""
    e = re.sub(r"(?<=[0-9A-Fa-f])_(?=[0-9A-Fa-f])", "", expr.strip())

    def repl(m):
        name = m.group(0)
        if name not in env:
            raise KeyError(name)
        return str(env[name])

    e = IDENT.sub(repl, e)
    if not ALLOWED_EXPR.fullmatch(e):
        raise ValueError(f"unsupported expression: {expr!r}")
    return int(eval(e, {"__builtins__": {}}, {}))


def rust_consts(path: pathlib.Path) -> dict:
    """Parse `pub const NAME: <int type> = expr;` in file order."""
    env = {}
    for m in CONST_RE.finditer(path.read_text(encoding="utf-8")):
        name, expr = m.group(1), m.group(2)
        env[name] = eval_rust_int(expr, env)
    return env


def rust_ident_list(text: str, const_name: str) -> list:
    m = re.search(rf"pub const {const_name}: \[[^\]]+\] = \[(.*?)\];", text, re.S)
    if not m:
        raise KeyError(f"{const_name} list not found")
    return re.findall(r"[A-Z][A-Z0-9_]*", m.group(1))


def table_rows(text: str) -> list:
    """Markdown table rows as lists of stripped cells (separators skipped)."""
    rows = []
    for line in text.splitlines():
        s = line.strip()
        if not (s.startswith("|") and s.endswith("|")):
            continue
        cells = [c.strip() for c in s.strip("|").split("|")]
        if cells and all(re.fullmatch(r":?-{2,}:?", c) for c in cells if c):
            continue
        rows.append(cells)
    return rows


def load_docs() -> list:
    files = sorted(ABI_DOC.rglob("*.md"))
    if not files:
        raise FileNotFoundError(f"no ABI docs under {ABI_DOC}")
    return [(p.relative_to(ROOT).as_posix(), p.read_text(encoding="utf-8")) for p in files]


def main() -> int:
    errors = []
    try:
        errno_text = (ABI_SRC / "errno.rs").read_text(encoding="utf-8")
        errno_consts = rust_consts(ABI_SRC / "errno.rs")
        errno_names = rust_ident_list(errno_text, "ALL")

        syscall_text = (ABI_SRC / "syscall.rs").read_text(encoding="utf-8")
        syscall_consts = rust_consts(ABI_SRC / "syscall.rs")
        syscall_names = dict(
            re.findall(r"(SYS_[A-Z0-9_]+) => \"([a-z0-9_]+)\"", syscall_text)
        )
        stab_m = re.search(r"Some\(Stability::(\w+)\)", syscall_text)
        if not stab_m:
            raise KeyError("syscall_stability level not found")
        stability = stab_m.group(1).lower()

        layout_consts = rust_consts(ABI_SRC / "layout.rs")
        types_text = (ABI_SRC / "types.rs").read_text(encoding="utf-8")
        types_consts = rust_consts(ABI_SRC / "types.rs")
        status_consts = rust_consts(ABI_SRC / "status.rs")
        lib_consts = rust_consts(ABI_SRC / "lib.rs")
        if "USER_ABI_VERSION" not in lib_consts:
            raise KeyError("USER_ABI_VERSION not found")
    except Exception as exc:  # noqa: BLE001 - report parse failures clearly
        print(f"[abi-docs] FAIL: cannot parse src/user-abi: {exc}")
        return 1

    docs = load_docs()

    # ---- 1. `| `NAME` | value |` rows across docs/abi ----------------------
    doc_consts = {}
    for rel, text in docs:
        for cells in table_rows(text):
            if len(cells) < 2:
                continue
            name = cells[0].strip("`").strip()
            if not re.fullmatch(r"[A-Z][A-Z0-9_]*", name):
                continue
            val = cells[1].strip("`").strip()
            if not re.fullmatch(r"(0x[0-9A-Fa-f_]+|0o[0-7_]+|\d[\d_]*)", val):
                continue
            doc_consts[name] = (parse_int(val), rel)

    required = {}
    required.update({n: errno_consts[n] for n in errno_names})
    required.update(types_consts)
    required.update(layout_consts)
    required.update(status_consts)
    required["USER_ABI_VERSION"] = lib_consts["USER_ABI_VERSION"]
    for name, value in sorted(required.items()):
        if name not in doc_consts:
            errors.append(f"docs/abi: constant `{name}` ({value:#x}) is not documented")
        elif doc_consts[name][0] != value:
            errors.append(
                f"docs/abi: `{name}` = {doc_consts[name][0]:#x} in "
                f"{doc_consts[name][1]}, crate has {value:#x}"
            )

    # ---- 2. syscall table (number, name, stability, errors) ----------------
    syscall_by_nr = {}
    for name, value in syscall_consts.items():
        if name.startswith("SYS_"):
            syscall_by_nr[value] = name
    documented = {}
    errno_set = {errno_consts[n] for n in errno_names}
    for rel, text in docs:
        for cells in table_rows(text):
            if len(cells) < 3 or not re.fullmatch(r"\d+", cells[0]):
                continue
            name = cells[1].strip("`").strip()
            if not name.startswith("SYS_"):
                continue
            nr = int(cells[0])
            if nr in documented:
                errors.append(f"docs/abi: syscall {nr} documented twice ({rel})")
            documented[nr] = (name, cells[2].strip().strip("`").strip().lower(), rel)
            if nr not in syscall_by_nr:
                errors.append(f"docs/abi: syscall {nr} ({name}) is not defined in syscall.rs")
                continue
            if name != syscall_by_nr[nr]:
                errors.append(
                    f"docs/abi: syscall {nr} documented as `{name}`, crate has `{syscall_by_nr[nr]}`"
                )
            if syscall_names.get(name) is None:
                errors.append(f"docs/abi: `{name}` has no `syscall_name()` arm")
            if len(cells) >= 3 and cells[2].strip().strip("`").strip().lower() != stability:
                errors.append(
                    f"docs/abi: `{name}` stability {cells[2]!r} != crate {stability!r}"
                )
            if len(cells) >= 6:
                for tok in re.findall(r"`([^`]+)`", cells[5]):
                    if re.fullmatch(r"E[A-Z0-9]+", tok) and parse_int_errno(tok, errno_consts) not in errno_set:
                        errors.append(f"docs/abi: `{name}` lists unknown errno `{tok}`")
    for nr in sorted(syscall_by_nr):
        if nr not in documented:
            errors.append(
                f"docs/abi: syscall {nr} (`{syscall_by_nr[nr]}`) is missing from the syscall table"
            )

    # ---- 3. struct layouts -------------------------------------------------
    sizes = {
        m.group(1): int(m.group(2))
        for m in re.finditer(r"size_of::<(\w+)>\(\) == (\d+)", types_text)
    }
    aligns = {
        m.group(1): int(m.group(2))
        for m in re.finditer(r"align_of::<(\w+)>\(\) == (\d+)", types_text)
    }
    offsets = {}
    for m in re.finditer(r"offset_of!\((\w+), (\w+)\), (\d+)", types_text):
        offsets.setdefault(m.group(1), {})[m.group(2)] = int(m.group(3))

    structs_text = (ABI_DOC / "structs.md").read_text(encoding="utf-8")
    doc_structs = {}
    for block in re.split(r"(?m)^### ", structs_text)[1:]:
        heading = block.splitlines()[0].strip()
        m = re.fullmatch(r"`(\w+)`", heading)
        if not m:
            continue
        name = m.group(1)
        size_m = re.search(r"大小[:：]\s*(\d+)", block)
        align_m = re.search(r"对齐[:：]\s*(\d+)", block)
        fields = []
        for cells in table_rows(block):
            if len(cells) >= 4 and re.fullmatch(r"\d+", cells[0]) and re.fullmatch(r"\d+", cells[1]):
                field = cells[2].strip("`").strip()
                if re.fullmatch(r"\w+", field):
                    fields.append((int(cells[0]), int(cells[1]), field))
        doc_structs[name] = {
            "size": int(size_m.group(1)) if size_m else None,
            "align": int(align_m.group(1)) if align_m else None,
            "fields": fields,
        }

    for name, size in sorted(sizes.items()):
        if name not in doc_structs:
            errors.append(f"docs/abi: struct `{name}` has no layout section")
            continue
        sec = doc_structs[name]
        if sec["size"] != size:
            errors.append(f"docs/abi: `{name}` size {sec['size']} != crate {size}")
        if name in aligns and sec["align"] != aligns[name]:
            errors.append(f"docs/abi: `{name}` align {sec['align']} != crate {aligns[name]}")
        fields = sec["fields"]
        running = 0
        for off, fsize, fname in fields:
            if off != running:
                errors.append(
                    f"docs/abi: `{name}` field `{fname}` offset {off} != contiguous {running} (implicit padding?)"
                )
            running = off + fsize
        if fields and running != size:
            errors.append(
                f"docs/abi: `{name}` field sizes sum to {running}, struct size is {size} (padding?)"
            )
        if name in offsets:
            want = offsets[name]
            got = {f: o for o, _, f in fields}
            if got != want:
                errors.append(
                    f"docs/abi: `{name}` offsets {got} != offset_of! assertions {want}"
                )

    if errors:
        for e in errors:
            print(f"[abi-docs] mismatch: {e}")
        return 1
    print(
        f"[abi-docs] ok: {len(syscall_by_nr)} syscalls (all {stability}), "
        f"{len(errno_names)} errno, {len(required)} constants and "
        f"{len(sizes)} struct layouts match src/user-abi"
    )
    return 0


def parse_int_errno(tok: str, errno_consts: dict) -> int:
    """Value of an errno name; a typo returns -1 so the caller reports it."""
    return errno_consts.get(tok, -1)


if __name__ == "__main__":
    sys.exit(main())
