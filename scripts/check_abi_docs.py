#!/usr/bin/env python3
"""Guard `docs/abi/` against `src/user-abi` (stage 7.0.3, hardened in 7.0.4).

The auditable ABI document set must agree with the numbers frozen in the
`snake-user-abi` crate. Checked here on every regression:

* every integer `pub const` (any identifier spelling) in `errno.rs`,
  `types.rs`, `layout.rs`, `status.rs`, `lib.rs` and the non-`SYS_*` constants
  of `syscall.rs` is documented in a `| `NAME` | value |` table row with the
  exact value, and no documented constant is unknown to the crate; a scalar
  `pub const` whose type is not an integer type is reported instead of being
  silently skipped;
* `errno::ALL` lists exactly the errno constants defined in `errno.rs`;
* every `SYS_*` number, name, per-syscall stability and error-code column in
  the `docs/abi/syscalls.md` table matches `syscall.rs` constants,
  `syscall_name()` and `syscall_stability()` (one `match` arm per syscall, no
  shared global level);
* every per-syscall contract section (`### N. `SYS_X` — name`) exists exactly
  once per documented syscall, its heading name equals `syscall_name()` and
  its `**Stability**` / `**Errors**` lines equal the table row;
* every cross-boundary struct in `types.rs` has a layout section whose size,
  alignment and field offsets match the `size_of`/`align_of`/`offset_of!`
  assertions, with contiguous fields (no implicit padding); every `pub
  struct` must have `size_of`, `align_of!` and `offset_of!` assertions and
  the `offset_of!` set must cover every documented field (missing assertions
  are errors, not silent skips; type aliases such as `PipeFds` only need
  `size_of`); a layout section without a crate struct is an error;
* `SYS_*` numbers form a contiguous, duplicate-free range `1..=SYSCALL_MAX`;
* every `KEY_*` constant in `types.rs` matches the discriminant of the kernel
  `input::Key` enum (``KEY_<SNAKE>`` for ``Variant``) and vice versa.

Run from `scripts/check.ps1` right after `scripts/check_fixtures.py`.

`--root PATH` runs the checks against another checkout (used by `--selftest`);
`--selftest` copies the ABI inputs to a temporary directory, injects known
corruptions (missing `offset_of!`/`align_of!` assertion, a hole in the
`SYS_*` numbers, an undocumented lower-case constant, a non-integer
constant type) and asserts that the guard rejects each one.
"""

import pathlib
import re
import shutil
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parent.parent
ABI_SRC = ROOT / "src" / "user-abi" / "src"
ABI_DOC = ROOT / "docs" / "abi"

IDENT = re.compile(r"(?<![0-9A-Za-z_])[A-Za-z_][A-Za-z0-9_]*")
# `pub const NAME: TYPE = EXPR;` where TYPE may be `[T; N]` or a scalar type.
CONST_RE = re.compile(
    r"pub const ([A-Za-z_][A-Za-z0-9_]*): ((?:\[[^\]]*\]|[^=;])+?) = (.*?);", re.S
)
INT_TYPES = {
    "u8", "u16", "u32", "u64", "usize",
    "i8", "i16", "i32", "i64", "isize",
    "Errno",
}
ALLOWED_EXPR = re.compile(r"[0-9a-fA-FxXoO+\-*/()<>|& ]+")
STABILITIES = {"stable", "testing", "deprecated"}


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
    """All integer `pub const` items in file order; other consts are errors."""
    env = {}
    for m in CONST_RE.finditer(path.read_text(encoding="utf-8")):
        name, ty, expr = m.group(1), m.group(2).strip(), m.group(3)
        if ty.startswith("["):
            continue  # arrays such as errno::ALL are handled separately
        if ty not in INT_TYPES:
            raise ValueError(f"{path.name}: const `{name}` has unhandled type `{ty}`")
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


def errno_tokens(cell: str) -> set:
    """Backticked errno names in a table cell or contract line."""
    return {
        tok
        for tok in re.findall(r"`([^`]+)`", cell)
        if re.fullmatch(r"E[A-Z0-9]+", tok)
    }


def set_root(root: pathlib.Path) -> None:
    """Point the ABI inputs at another checkout (see `--root`)."""
    global ROOT, ABI_SRC, ABI_DOC
    ROOT = root
    ABI_SRC = ROOT / "src" / "user-abi" / "src"
    ABI_DOC = ROOT / "docs" / "abi"


SELFTEST_CASES = (
    "missing offset_of!",
    "missing align_of!",
    "SYS_* number hole",
    "undocumented lower-case constant",
    "non-integer constant type",
    "kernel Key discriminant drift from KEY_*",
)


def selftest() -> int:
    """Negative self-test: corrupt a temporary copy and expect rejection."""
    script = pathlib.Path(__file__).resolve()
    repo = pathlib.Path(__file__).resolve().parent.parent
    rel_files = [
        p.relative_to(repo)
        for p in sorted((repo / "src" / "user-abi" / "src").glob("*.rs"))
    ] + [
        p.relative_to(repo)
        for p in sorted((repo / "docs" / "abi").rglob("*.md"))
    ] + [pathlib.Path("src/kernel/src/input/mod.rs")]

    def copy_inputs(dst: pathlib.Path) -> None:
        for rel in rel_files:
            target = dst / rel
            target.parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(repo / rel, target)

    def run_guard(root: pathlib.Path):
        return subprocess.run(
            [sys.executable, str(script), "--root", str(root)],
            capture_output=True, text=True, encoding="utf-8", errors="replace",
        )

    def edit(rel: str, old: str, new: str) -> None:
        path = case / rel
        text = path.read_text(encoding="utf-8")
        if old not in text:
            raise AssertionError(f"selftest mutation source {old!r} not found in {rel}")
        path.write_text(text.replace(old, new), encoding="utf-8")

    def drop_lines(rel: str, pattern: str) -> None:
        path = case / rel
        lines = path.read_text(encoding="utf-8").splitlines(keepends=True)
        kept = [line for line in lines if not re.search(pattern, line)]
        if len(kept) == len(lines):
            raise AssertionError(f"selftest mutation pattern {pattern!r} matched nothing in {rel}")
        path.write_text("".join(kept), encoding="utf-8")

    types_rs = "src/user-abi/src/types.rs"
    syscall_rs = "src/user-abi/src/syscall.rs"

    def mutate_missing_offset_of():
        drop_lines(types_rs, r"offset_of!\(Stat,")

    def mutate_missing_align_of():
        drop_lines(types_rs, r"align_of::<PollFd>\(\) ==")

    def mutate_number_hole():
        edit(syscall_rs, "pub const SYS_POLL: u64 = 26;", "pub const SYS_POLL: u64 = 27;")

    def mutate_lowercase_const():
        path = case / types_rs
        path.write_text(path.read_text(encoding="utf-8") + "\npub const hidden_flag: u32 = 0x40;\n", encoding="utf-8")

    def mutate_bad_const_type():
        path = case / types_rs
        path.write_text(path.read_text(encoding="utf-8") + '\npub const BAD_TYPE: &str = "x";\n', encoding="utf-8")

    def mutate_kernel_key_drift():
        edit("src/kernel/src/input/mod.rs", "    A = 0x04,", "    A = 0x05,")

    cases = (
        (mutate_missing_offset_of, "has no offset_of! assertions"),
        (mutate_missing_align_of, "has no align_of! assertion"),
        (mutate_number_hole, "must be contiguous"),
        (mutate_lowercase_const, "is not documented"),
        (mutate_bad_const_type, "unhandled type"),
        (mutate_kernel_key_drift, "KEY_A"),
    )

    with tempfile.TemporaryDirectory() as tmp:
        tmp = pathlib.Path(tmp)
        base = tmp / "base"
        copy_inputs(base)
        res = run_guard(base)
        if res.returncode != 0:
            print(f"[abi-docs] selftest FAIL: baseline copy must pass (exit {res.returncode}):")
            print(res.stdout + res.stderr)
            return 1
        for idx, (mutate, expected) in enumerate(cases):
            case = tmp / f"case{idx}"
            copy_inputs(case)
            mutate()
            res = run_guard(case)
            output = res.stdout + res.stderr
            if res.returncode == 0 or expected not in output:
                print(
                    f"[abi-docs] selftest FAIL: `{SELFTEST_CASES[idx]}` was not rejected with "
                    f"{expected!r} (exit {res.returncode}):"
                )
                print(output)
                return 1
    print(
        f"[abi-docs] selftest ok: baseline passes, {len(cases)} negative cases rejected"
    )
    return 0


def main(argv=None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    selftest_mode = False
    while args:
        arg = args.pop(0)
        if arg == "--root" and args:
            set_root(pathlib.Path(args.pop(0)).resolve())
        elif arg == "--selftest":
            selftest_mode = True
        else:
            print(f"[abi-docs] FAIL: unknown argument: {arg}")
            return 1
    if selftest_mode:
        return selftest()
    errors = []
    try:
        errno_text = (ABI_SRC / "errno.rs").read_text(encoding="utf-8")
        errno_consts = rust_consts(ABI_SRC / "errno.rs")
        errno_names = rust_ident_list(errno_text, "ALL")
        if set(errno_names) != set(errno_consts):
            errors.append(
                "src/user-abi: errno::ALL does not list exactly the defined errno constants "
                f"(missing {sorted(set(errno_consts) - set(errno_names))}, "
                f"extra {sorted(set(errno_names) - set(errno_consts))})"
            )

        syscall_text = (ABI_SRC / "syscall.rs").read_text(encoding="utf-8")
        syscall_all = rust_consts(ABI_SRC / "syscall.rs")
        syscall_consts = {k: v for k, v in syscall_all.items() if k.startswith("SYS_")}
        syscall_names = dict(
            re.findall(r'(SYS_[A-Z0-9_]+) => "([a-z0-9_]+)"', syscall_text)
        )
        stabilities = dict(
            re.findall(r"(SYS_[A-Z0-9_]+) => Some\(Stability::(\w+)\)", syscall_text)
        )
        for name in sorted(set(syscall_consts) - set(stabilities)):
            errors.append(f"src/user-abi: `{name}` has no `syscall_stability()` arm")
        for name in sorted(set(stabilities) - set(syscall_consts)):
            errors.append(f"src/user-abi: `syscall_stability()` arm `{name}` is not a SYS_* constant")
        for name in sorted(set(syscall_consts) - set(syscall_names)):
            errors.append(f"src/user-abi: `{name}` has no `syscall_name()` arm")
        for name in sorted(set(syscall_names) - set(syscall_consts)):
            errors.append(f"src/user-abi: `syscall_name()` arm `{name}` is not a SYS_* constant")
        max_nr = syscall_all.get("SYSCALL_MAX")
        if max_nr is None:
            errors.append("src/user-abi: `SYSCALL_MAX` constant not found")
        else:
            numbers = sorted(syscall_consts.values())
            if numbers != list(range(1, max_nr + 1)):
                errors.append(
                    "src/user-abi: SYS_* numbers must be contiguous 1..=SYSCALL_MAX "
                    f"({max_nr}) without duplicates, got {numbers}"
                )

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
            parsed = parse_int(val)
            if name in doc_consts and doc_consts[name][0] != parsed:
                errors.append(
                    f"docs/abi: `{name}` documented with conflicting values "
                    f"{doc_consts[name][0]:#x} ({doc_consts[name][1]}) and {parsed:#x} ({rel})"
                )
            doc_consts[name] = (parsed, rel)

    required = {}
    required.update(errno_consts)
    required.update(types_consts)
    required.update(layout_consts)
    required.update(status_consts)
    required.update(lib_consts)
    required.update({k: v for k, v in syscall_all.items() if not k.startswith("SYS_")})
    for name, value in sorted(required.items()):
        if name not in doc_consts:
            errors.append(f"docs/abi: constant `{name}` ({value:#x}) is not documented")
        elif doc_consts[name][0] != value:
            errors.append(
                f"docs/abi: `{name}` = {doc_consts[name][0]:#x} in "
                f"{doc_consts[name][1]}, crate has {value:#x}"
            )
    for name, (value, rel) in sorted(doc_consts.items()):
        if name not in required:
            errors.append(
                f"docs/abi: `{name}` = {value:#x} in {rel} is not a constant of src/user-abi"
            )

    # ---- 2. syscall table (number, name, stability, signature, errors) -----
    syscall_by_nr = {value: name for name, value in syscall_consts.items()}
    documented = {}
    errno_set = set(errno_consts.values())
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
            stability_cell = cells[2].strip().strip("`").strip().lower()
            if len(cells) < 6:
                errors.append(f"docs/abi: `{name}` table row needs 6 columns (got {len(cells)})")
            errs = errno_tokens(cells[5]) if len(cells) >= 6 else set()
            documented[nr] = {
                "name": name,
                "stability": stability_cell,
                "signature": cells[3].strip().strip("`").strip() if len(cells) >= 6 else "",
                "errors": errs,
                "rel": rel,
            }
            if nr not in syscall_by_nr:
                errors.append(f"docs/abi: syscall {nr} ({name}) is not defined in syscall.rs")
                continue
            if name != syscall_by_nr[nr]:
                errors.append(
                    f"docs/abi: syscall {nr} documented as `{name}`, crate has `{syscall_by_nr[nr]}`"
                )
            crate_stability = stabilities.get(name, "").lower()
            if stability_cell != crate_stability:
                errors.append(
                    f"docs/abi: `{name}` stability {stability_cell!r} != crate {crate_stability!r}"
                )
            if stability_cell not in STABILITIES:
                errors.append(f"docs/abi: `{name}` has invalid stability {stability_cell!r}")
            for tok in sorted(errs):
                if errno_consts.get(tok, -1) not in errno_set:
                    errors.append(f"docs/abi: `{name}` lists unknown errno `{tok}`")
    for nr in sorted(syscall_by_nr):
        if nr not in documented:
            errors.append(
                f"docs/abi: syscall {nr} (`{syscall_by_nr[nr]}`) is missing from the syscall table"
            )

    # ---- 3. per-syscall contract sections ----------------------------------
    syscalls_text = (ABI_DOC / "syscalls.md").read_text(encoding="utf-8")
    entries = {}
    current = None
    for line in syscalls_text.splitlines():
        heading = re.match(r"^### (\d+)\. `(SYS_[A-Z0-9_]+)` — ([a-z0-9_]+)\s*$", line)
        if heading:
            nr, name, label = int(heading.group(1)), heading.group(2), heading.group(3)
            if nr in entries:
                errors.append(f"docs/abi: syscall {nr} has two contract sections")
            current = {"nr": nr, "name": name, "label": label, "stability": None, "errors": None}
            entries[nr] = current
            continue
        if line.startswith("### "):
            current = None
            continue
        if current is None:
            continue
        stab = re.match(r"^- \*\*Stability\*\*：(\w+)", line)
        if stab:
            current["stability"] = stab.group(1).lower()
        err = re.match(r"^- \*\*Errors\*\*：(.*)$", line)
        if err:
            current["errors"] = errno_tokens(err.group(1))
    for nr, entry in sorted(entries.items()):
        name = entry["name"]
        if nr not in documented:
            errors.append(f"docs/abi: contract section {nr} (`{name}`) has no table row")
            continue
        row = documented[nr]
        if row["name"] != name:
            errors.append(
                f"docs/abi: contract section {nr} is `{name}`, table row is `{row['name']}`"
            )
        if entry["label"] != syscall_names.get(name, ""):
            errors.append(
                f"docs/abi: `{name}` heading name {entry['label']!r} != "
                f"`syscall_name()` {syscall_names.get(name, '')!r}"
            )
        if not row["signature"].startswith(entry["label"] + "("):
            errors.append(
                f"docs/abi: `{name}` signature {row['signature']!r} does not start with "
                f"`{entry['label']}(`"
            )
        if entry["stability"] != row["stability"]:
            errors.append(
                f"docs/abi: `{name}` contract Stability {entry['stability']!r} != table {row['stability']!r}"
            )
        if entry["errors"] != row["errors"]:
            errors.append(
                f"docs/abi: `{name}` contract Errors {sorted(entry['errors'] or [])} != "
                f"table {sorted(row['errors'])}"
            )
    for nr in sorted(documented):
        if nr not in entries:
            errors.append(
                f"docs/abi: syscall {nr} (`{documented[nr]['name']}`) has no per-syscall contract section"
            )

    # ---- 4. struct layouts -------------------------------------------------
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
    structs_defined = set(re.findall(r"pub struct (\w+)", types_text))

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

    for name in sorted(doc_structs):
        if name not in sizes:
            errors.append(f"docs/abi: struct `{name}` has a layout section but no crate struct")
    for name in sorted(structs_defined):
        if name not in sizes:
            errors.append(f"src/user-abi: struct `{name}` has no size_of! assertion in types.rs")
        if name not in doc_structs:
            errors.append(f"docs/abi: struct `{name}` has no layout section")
    for name, size in sorted(sizes.items()):
        if name not in doc_structs:
            if name not in structs_defined:
                errors.append(f"docs/abi: struct `{name}` has no layout section")
            continue
        sec = doc_structs[name]
        is_struct = name in structs_defined
        if sec["size"] != size:
            errors.append(f"docs/abi: `{name}` size {sec['size']} != crate {size}")
        if name in aligns:
            if sec["align"] != aligns[name]:
                errors.append(f"docs/abi: `{name}` align {sec['align']} != crate {aligns[name]}")
        elif is_struct:
            errors.append(f"src/user-abi: struct `{name}` has no align_of! assertion in types.rs")
        fields = sec["fields"]
        field_names = [f for _, _, f in fields]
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
            if is_struct and set(want) != set(field_names):
                errors.append(
                    f"src/user-abi: struct `{name}` offset_of! assertions cover {sorted(want)} "
                    f"but documented fields are {sorted(field_names)}"
                )
        elif is_struct:
            errors.append(f"src/user-abi: struct `{name}` has no offset_of! assertions in types.rs")

    # ---- 3b. KEY_* constants vs kernel input::Key discriminants -------------
    kernel_mod_path = ROOT / "src" / "kernel" / "src" / "input" / "mod.rs"
    try:
        kernel_mod_text = kernel_mod_path.read_text(encoding="utf-8")
        enum_m = re.search(r"pub enum Key \{(.*?)\n\}", kernel_mod_text, re.S)
        if not enum_m:
            raise ValueError("input::Key enum not found")
        disc = {
            m.group(1): parse_int(m.group(2))
            for m in re.finditer(
                r"^\s*(\w+)\s*=\s*(0x[0-9A-Fa-f]+|\d+)\s*,\s*$",
                enum_m.group(1),
                re.M,
            )
        }
        expected_keys = {}
        for variant, usage in sorted(disc.items()):
            cname = "KEY_" + re.sub(r"([a-z])([A-Z])", r"\1_\2", variant).upper()
            expected_keys[cname] = (usage, variant)
        crate_keys = {k: v for k, v in types_consts.items() if k.startswith("KEY_")}
        for cname, (usage, variant) in sorted(expected_keys.items()):
            if cname not in crate_keys:
                errors.append(
                    f"key codes: types.rs is missing `{cname}` for kernel `Key::{variant}`"
                )
            elif crate_keys[cname] != usage:
                errors.append(
                    f"key codes: `{cname}` = {crate_keys[cname]:#x} in types.rs != kernel "
                    f"`input::Key::{variant}` discriminant {usage:#x}"
                )
        for cname in sorted(set(crate_keys) - set(expected_keys)):
            errors.append(
                f"key codes: `{cname}` in types.rs has no matching kernel `input::Key` variant"
            )
    except Exception as exc:  # noqa: BLE001
        errors.append(f"key codes: cannot parse kernel input::Key ({exc})")

    if errors:
        for e in errors:
            print(f"[abi-docs] mismatch: {e}")
        return 1
    by_stab = {}
    for info in documented.values():
        by_stab[info["stability"]] = by_stab.get(info["stability"], 0) + 1
    summary = ", ".join(f"{k}={v}" for k, v in sorted(by_stab.items()))
    print(
        f"[abi-docs] ok: {len(syscall_by_nr)} syscalls ({summary}), "
        f"{len(errno_names)} errno, {len(required)} constants and "
        f"{len(sizes)} struct layouts match src/user-abi"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
