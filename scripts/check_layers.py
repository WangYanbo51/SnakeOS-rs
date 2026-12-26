#!/usr/bin/env python3
"""Layering guard for the SnakeOS-rs kernel module graph.

Scans every `.rs` file under `src/kernel/src` and checks:
  - `crate::<mod>` / `$crate::<mod>` paths (and `$crate::{...}` brace imports),
  - `use` trees (nested `{...}`, `self`, leading `super` chains of any depth,
    `as` aliases, bare module imports) resolved relative to the file's module
    directory, plus subsequent code references through module aliases
    (`use crate::fs as f;` + `f::runtime::...`),
  - inline `super::super::<mod>::...` code paths resolved by `super` depth,
  - `global_asm!` external symbol references: branch targets and
    `[rip + SYM]` operands must resolve to symbols owned by the same
    top-level module (`#[no_mangle]` items, `global_asm!` labels/`.global`s or
    local `extern "C"` declarations), unless explicitly whitelisted here.
    (`asm!` `sym` operands are Rust paths and are caught by the path rules.)
  - `macro_rules!` bodies expanding only to `$crate::log`,
  - top-level module graph acyclicity against `docs/DESIGN.md` C-LAYER-1.
    The neutral block layer (`block`) is shared by `drivers` and `fs`; there
    is no special-case edge anymore.

`--root PATH` points the guard at another repository root; `--selftest` copies
the kernel source tree to a temporary directory and verifies that injected
`super` escapes, alias escapes and cross-module/unowned assembly symbol
references are rejected. Known remaining limits: checks top-level module
granularity (not intra-module sibling files), and `ui`/`boot`/`main`
have wide C-LAYER-1 allowances (see DESIGN §5.2).

Exit code 0 = ok, 1 = violations (printed one per line).
"""

import argparse
import os
import pathlib
import re
import shutil
import sys
import tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))

MODULES = {
    "arch",
    "block",
    "boot",
    "diag",
    "drivers",
    "entry",
    "error",
    "fs",
    "input",
    "log",
    "main",
    "mm",
    "serial",
    "sys",
    "task",
    "ui",
}

# Allowed direct dependencies per module (docs/DESIGN.md C-LAYER-1).
# `None` means an assembly/orchestration point (`main.rs`, `boot.rs`) may
# reference every module.
ALLOWED = {
    "log": set(),
    "error": set(),
    "entry": set(),
    "arch": {"error", "log"},
    "mm": {"arch", "error", "log"},
    "sys": {"arch", "task", "mm", "fs", "input", "error", "log"},
    "task": {"arch", "mm", "error", "log"},
    "input": {"arch", "error", "log"},
    "block": {"task", "error"},
    "fs": {"block", "task", "error", "log"},
    "drivers": {"arch", "block", "mm", "task", "input", "error", "log"},
    "serial": {"arch"},
    "diag": {"arch", "block", "drivers", "input", "error", "log"},
    "ui": {"arch", "diag", "drivers", "error", "input", "log", "mm", "task"},
    "boot": None,
    "main": None,
}

# Explicitly allowed cross-module symbols referenced from global_asm! text.
# `entry`'s bootstrap `_start` jumps to `main`'s `kmain` C entry point; all
# other cross-module assembly symbol links must go through Rust interfaces.
ASM_CROSS_MODULE_WHITELIST = {
    ("entry", "main", "kmain"),
}

REGISTER_NAMES = {
    "rax", "rbx", "rcx", "rdx", "rsi", "rdi", "rbp", "rsp",
    "eax", "ebx", "ecx", "edx", "esi", "edi", "ebp", "esp",
    "ax", "bx", "cx", "dx", "si", "di", "bp", "sp",
    "al", "ah", "bl", "bh", "cl", "ch", "dl", "dh",
    "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15",
    "r8d", "r9d", "r10d", "r11d", "r12d", "r13d", "r14d", "r15d",
    "r8w", "r9w", "r10w", "r11w", "r12w", "r13w", "r14w", "r15w",
    "r8b", "r9b", "r10b", "r11b", "r12b", "r13b", "r14b", "r15b",
}


# ---------------------------------------------------------------------------
# Lexical helpers (comments / strings)
# ---------------------------------------------------------------------------


def _scan_string_literals(src):
    """Return (full_start, inner_start, inner_end, full_end) for string literals.

    Handles raw strings (r#"..."#), byte strings and normal quoted strings,
    skipping comments.
    """
    spans = []
    i = 0
    n = len(src)
    while i < n:
        if src.startswith("//", i):
            j = src.find("\n", i)
            i = n if j < 0 else j + 1
            continue
        if src.startswith("/*", i):
            depth = 1
            i += 2
            while i < n and depth:
                if src.startswith("/*", i):
                    depth += 1
                    i += 2
                elif src.startswith("*/", i):
                    depth -= 1
                    i += 2
                else:
                    i += 1
            continue
        start = i
        quote_at = i
        hashes = 0
        if src[i] == "b" and i + 1 < n and src[i + 1] == "r":
            quote_at = i + 1
        if src[quote_at] == "r" and quote_at + 1 < n and src[quote_at + 1] in ('"', "#"):
            j = quote_at + 1
            while j < n and src[j] == "#":
                hashes += 1
                j += 1
            if j < n and src[j] == '"':
                inner_start = j + 1
                closing = '"' + "#" * hashes
                k = src.find(closing, inner_start)
                if k < 0:
                    break
                spans.append((start, inner_start, k, k + len(closing)))
                i = k + len(closing)
                continue
        if src[i] == "b" and i + 1 < n and src[i + 1] == '"':
            quote_at = i + 1
        if src[quote_at] == '"':
            inner_start = quote_at + 1
            j = inner_start
            while j < n:
                if src[j] == "\\":
                    j += 2
                    continue
                if src[j] == '"':
                    break
                if src[j] == "\n":
                    break
                j += 1
            end_inner = j
            end_full = min(j + 1, n) if j < n and src[j] == '"' else j
            spans.append((start, inner_start, end_inner, end_full))
            i = end_full
            continue
        i += 1
    return spans


def _strip_with_spans(src, keep_strings):
    spans = _scan_string_literals(src)
    by_start = {s[0]: s for s in spans}
    out = []
    i = 0
    n = len(src)
    while i < n:
        if i in by_start:
            full_s, inner_s, inner_e, full_e = by_start[i]
            if keep_strings:
                out.append(src[full_s:full_e])
            else:
                out.append('""')
                out.extend("\n" for ch in src[inner_s:inner_e] if ch == "\n")
            i = full_e
            continue
        if src.startswith("//", i):
            j = src.find("\n", i)
            if j < 0:
                break
            out.append("\n")
            i = j + 1
            continue
        if src.startswith("/*", i):
            depth = 1
            i += 2
            while i < n and depth:
                if src.startswith("/*", i):
                    depth += 1
                    i += 2
                elif src.startswith("*/", i):
                    depth -= 1
                    i += 2
                else:
                    if src[i] == "\n":
                        out.append("\n")
                    i += 1
            continue
        out.append(src[i])
        i += 1
    return "".join(out)


def strip_comments_and_strings(src):
    return _strip_with_spans(src, False)


def strip_comments(src):
    return _strip_with_spans(src, True)


def line_of(text, pos):
    return text.count("\n", 0, pos) + 1


def module_name(rel_under_src):
    parts = rel_under_src.replace("\\", "/").split("/")
    if len(parts) == 1:
        return parts[0][:-3]
    return parts[0]


def dir_parts_of(rel_under_src):
    return rel_under_src.replace("\\", "/").split("/")[:-1]


def matching_brace(text, open_idx, open_ch="{", close_ch="}"):
    depth = 0
    for i in range(open_idx, len(text)):
        if text[i] == open_ch:
            depth += 1
        elif text[i] == close_ch:
            depth -= 1
            if depth == 0:
                return i
    return -1


def top_level_items(inner):
    items = []
    depth = 0
    cur = []
    for ch in inner:
        if ch in "{([":
            depth += 1
            cur.append(ch)
        elif ch in "})]":
            depth -= 1
            cur.append(ch)
        elif ch == "," and depth == 0:
            items.append("".join(cur))
            cur = []
        else:
            cur.append(ch)
    if "".join(cur).strip():
        items.append("".join(cur))
    heads = []
    for item in items:
        m = re.match(r"\s*(?:self::)?([A-Za-z_][A-Za-z0-9_]*)", item)
        if m:
            heads.append(m.group(1))
    return heads


# ---------------------------------------------------------------------------
# `use` tree parsing and path resolution
# ---------------------------------------------------------------------------

_TOKEN_RE = re.compile(r"\s*(\$crate|[A-Za-z_][A-Za-z0-9_]*|::|[{}*,])")


def _tokens(s):
    toks = []
    i = 0
    while i < len(s):
        m = _TOKEN_RE.match(s, i)
        if not m:
            i += 1
            continue
        toks.append(m.group(1))
        i = m.end()
    # Separate `as` keyword is already an identifier token; nothing else needed.
    return toks


def _matching_token(toks, idx):
    depth = 0
    for j in range(idx, len(toks)):
        if toks[j] == "{":
            depth += 1
        elif toks[j] == "}":
            depth -= 1
            if depth == 0:
                return j
    return -1


def _parse_use_tokens(toks, prefix, out):
    """Append `(segments, alias_or_None)` leaves of a comma-separated use tree."""
    i = 0
    n = len(toks)
    while i < n:
        while i < n and toks[i] == ",":
            i += 1
        if i >= n or toks[i] == "}":
            break
        cur = list(prefix)
        while i < n:
            t = toks[i]
            if t == "::":
                i += 1
                continue
            if t == "{":
                close = _matching_token(toks, i)
                if close < 0:
                    close = n
                _parse_use_tokens(toks[i + 1 : close], cur, out)
                i = close + 1
                break
            if t == "*":
                out.append((cur + ["*"], None))
                i += 1
                break
            if t == "as":
                alias = toks[i + 1] if i + 1 < n else None
                out.append((cur, alias))
                i += 2
                break
            if t == ",":
                out.append((cur, None))
                i += 1
                break
            cur.append(t)
            i += 1
            if i < n and toks[i] in ("::", "as"):
                continue
            out.append((cur, None))
            break
        # Advance to next top-level comma (or end of enclosing brace list).
        depth = 0
        while i < n:
            if toks[i] == "{":
                depth += 1
            elif toks[i] == "}":
                if depth == 0:
                    return
                depth -= 1
            elif toks[i] == "," and depth == 0:
                i += 1
                break
            i += 1


def parse_use_leaves(body):
    leaves = []
    _parse_use_tokens(_tokens(body), [], leaves)
    return leaves


def resolve_segments(raw_segs, dir_parts):
    """Resolve `use`/path segments to crate-root-relative module segments."""
    if not raw_segs:
        return None
    first = raw_segs[0]
    rest = list(raw_segs[1:])
    if first in ("crate", "$crate"):
        out = []
    elif first == "self":
        out = list(dir_parts)
    elif first == "super":
        out = list(dir_parts)
        if out:
            out.pop()
    elif first in MODULES:
        return list(raw_segs)
    else:
        return None

    while rest and rest[0] == "super":
        if out:
            out.pop()
        rest.pop(0)
    rest = [s for s in rest if s != "self"]
    out.extend(rest)
    return out


def extract_path_chain(text, start_pos):
    segs = []
    i = start_pos
    n = len(text)
    # Skip optional leading `::` (when called right after `crate::fs`).
    while i < n:
        while i < n and text[i].isspace():
            i += 1
        if text.startswith("::", i):
            i += 2
            continue
        break
    while i < n:
        while i < n and text[i].isspace():
            i += 1
        m = re.match(r"[A-Za-z_][A-Za-z0-9_]*", text[i:])
        if not m:
            break
        segs.append(m.group(0))
        i += m.end()
        j = i
        while j < n and text[j].isspace():
            j += 1
        if text.startswith("::", j):
            i = j + 2
            continue
        break
    return segs, i


# ---------------------------------------------------------------------------
# Assembly symbol ownership
# ---------------------------------------------------------------------------

NO_MANGLE_RE = re.compile(
    r"#\s*\[\s*no_mangle\s*\]\s*(?:pub(?:\s*\([^)]*\))?\s+)?(?:unsafe\s+)?"
    r'(?:extern\s+"C"\s+)?(?:static(?:\s+mut)?|fn)\s+([A-Za-z_][A-Za-z0-9_]*)'
)
EXTERN_C_FN_RE = re.compile(r'extern\s+"C"\s*\{([^}]*)\}', re.S)
ASM_GLOBAL_LABEL_RE = re.compile(r"(?m)^\s*([A-Za-z_][A-Za-z0-9_]*)\s*:\s*$")
ASM_DOT_GLOBAL_RE = re.compile(r"(?m)^\s*\.global\s+([A-Za-z_][A-Za-z0-9_]*)\s*$")
ASM_BRANCH_RE = re.compile(r"\b(?:call|jmp|j[a-z]{1,3})\s+([A-Za-z_][A-Za-z0-9_]*)")
ASM_RIP_RE = re.compile(r"\[\s*rip\s*[+-]\s*([A-Za-z_][A-Za-z0-9_]*)")


def collect_global_asm_bodies(raw_text):
    """Concatenated `global_asm!` string template bodies with `#` comments removed."""
    clean = strip_comments(raw_text)
    spans = _scan_string_literals(clean)
    mask = list(clean)
    for _fs, is_, ie, _fe in spans:
        for k in range(is_, ie):
            if mask[k] != "\n":
                mask[k] = " "
    mask_s = "".join(mask)

    bodies = []
    for m in re.finditer(r"\bglobal_asm!\s*\(", mask_s):
        open_idx = mask_s.find("(", m.start())
        close_idx = matching_brace(mask_s, open_idx, "(", ")")
        if close_idx < 0:
            continue
        for fs, is_, ie, _fe in spans:
            if open_idx < fs and ie < close_idx:
                asm = clean[is_:ie]
                lines = [ln[: ln.find("#")] if "#" in ln else ln for ln in asm.splitlines()]
                bodies.append("\n".join(lines))
    return "\n".join(bodies)


def local_asm_symbols(raw_text):
    owned = set(NO_MANGLE_RE.findall(strip_comments(raw_text)))
    asm = collect_global_asm_bodies(raw_text)
    owned.update(ASM_GLOBAL_LABEL_RE.findall(asm))
    owned.update(ASM_DOT_GLOBAL_RE.findall(asm))
    for m in EXTERN_C_FN_RE.finditer(strip_comments(raw_text)):
        owned.update(re.findall(r"fn\s+([A-Za-z_][A-Za-z0-9_]*)", m.group(1)))
    return owned


def asm_referenced_symbols(raw_text):
    asm = collect_global_asm_bodies(raw_text)
    refs = set(ASM_BRANCH_RE.findall(asm)) | set(ASM_RIP_RE.findall(asm))
    return {s for s in refs if s not in REGISTER_NAMES and not s.startswith(".L")}


# ---------------------------------------------------------------------------
# Per-file and crate-wide checks
# ---------------------------------------------------------------------------


def check_module_path(module, segs, pos, text, violations, relpath, edges):
    if not segs:
        return
    target = segs[0]
    if target not in MODULES or target == module:
        return
    edges.add(target)
    allowed = ALLOWED.get(module)
    if allowed is not None and target not in allowed:
        violations.append(
            f"{relpath}:{line_of(text, pos)}: {module} -> {target} is not an allowed dependency"
        )
def scan_file(module, dir_parts, raw_text, relpath, violations):
    text = strip_comments_and_strings(raw_text)
    edges = set()

    # Direct `crate::` / `$crate::` paths (captures submodule after module too,
    # so `crate::fs::runtime` in drivers is rejected by subpath check).
    for m in re.finditer(r"\$?crate::\s*([A-Za-z_][A-Za-z0-9_]*)", text):
        sub, _ = extract_path_chain(text, m.end())
        check_module_path(
            module, [m.group(1)] + sub[:1], m.start(), text, violations, relpath, edges
        )
    for m in re.finditer(r"\$?crate::\s*\{", text):
        close = matching_brace(text, m.end() - 1)
        if close >= 0:
            for head in top_level_items(text[m.end() : close]):
                check_module_path(module, [head], m.start(), text, violations, relpath, edges)

    # `macro_rules!` bodies may only expand to `$crate::log` (plus other macros).
    for m in re.finditer(r"macro_rules!\s+[A-Za-z_][A-Za-z0-9_]*\s*\{", text):
        close = matching_brace(text, m.end() - 1)
        body = text[m.end() - 1 : close + 1] if close >= 0 else text[m.end() - 1 :]
        for ref in re.finditer(r"\$crate::\s*([A-Za-z_][A-Za-z0-9_]*)", body):
            target = ref.group(1)
            if target in MODULES and target != "log":
                violations.append(
                    f"{relpath}:{line_of(text, m.start())}: macro_rules! body expands to $crate::{target} (only $crate::log is allowed)"
                )

    # `use` imports and module bindings for `as` aliases / bare module imports.
    bindings = {}
    local_mods = set(re.findall(r"\bmod\s+([A-Za-z_][A-Za-z0-9_]*)", text))
    for m in re.finditer(r"(?m)^\s*(?:pub(?:\s*\([^)]*\))?\s+)?use\s+([^;]+);", text):
        for raw_segs, alias in parse_use_leaves(m.group(1)):
            if not raw_segs:
                continue
            # In a submodule, bare `use diag::...` where `mod diag` is declared
            # locally refers to the local child module, not crate::diag.
            if (
                dir_parts
                and raw_segs[0] not in ("crate", "$crate", "self", "super")
                and raw_segs[0] in local_mods
            ):
                continue
            resolved = resolve_segments(raw_segs, dir_parts)
            if not resolved:
                continue
            check_module_path(module, resolved[:2], m.start(), text, violations, relpath, edges)
            if alias and alias != "_":
                bindings[alias] = resolved
            elif not alias and len(resolved) == 1 and resolved[0] in MODULES:
                bindings[resolved[0]] = resolved

    # References via module bindings (`f::runtime::...` or `f::{...}`).
    for alias, target_segs in bindings.items():
        for am in re.finditer(r"\b" + re.escape(alias) + r"::\s*", text):
            sub_segs, _ = extract_path_chain(text, am.end())
            sub_segs = [s for s in sub_segs if s != "self"]
            segs = list(target_segs) + sub_segs
            if segs and segs[0] in MODULES:
                check_module_path(module, segs[:2], am.start(), text, violations, relpath, edges)

    # Inline `super::super::<mod>::...` code paths.
    for sm in re.finditer(r"\b(?:super\s*::\s*)+", text):
        super_count = sm.group(0).count("super")
        segs_after, _ = extract_path_chain(text, sm.end())
        out = list(dir_parts)
        for _ in range(super_count):
            if out:
                out.pop()
        out.extend(s for s in segs_after if s != "self")
        if out and out[0] in MODULES:
            check_module_path(module, out[:2], sm.start(), text, violations, relpath, edges)

    owned = local_asm_symbols(raw_text)
    asm_refs = asm_referenced_symbols(raw_text)
    return edges, owned, asm_refs


def find_cycle(graph):
    WHITE, GRAY, BLACK = 0, 1, 2
    color = {m: WHITE for m in graph}
    stack = []

    def dfs(node):
        color[node] = GRAY
        stack.append(node)
        for nxt in sorted(graph.get(node, ())):
            if nxt not in color:
                continue
            if color[nxt] == GRAY:
                idx = stack.index(nxt)
                return stack[idx:] + [nxt]
            if color[nxt] == WHITE:
                found = dfs(nxt)
                if found:
                    return found
        stack.pop()
        color[node] = BLACK
        return None

    for node in sorted(graph):
        if color[node] == WHITE:
            found = dfs(node)
            if found:
                return found
    return None


def run_guard(src_dir, abi_root=ROOT):
    """Return (violations, file_count, edge_count, module_count)."""
    violations = []
    # Kernel code must import ABI numbers, including in nested modules.
    abi_dir = os.path.join(abi_root, "src", "user-abi", "src")
    with open(os.path.join(abi_dir, "errno.rs"), encoding="utf-8") as f:
        errno_names = set(re.findall(r"pub\s+const\s+(E[A-Z0-9_]+)\s*:\s*Errno\b", f.read()))
    graph = {}
    file_count = 0
    symbol_owner = {}
    file_records = []

    if not os.path.isdir(src_dir):
        return [f"source directory not found: {src_dir}"], 0, 0, 0

    for root, _dirs, files in os.walk(src_dir):
        for name in sorted(files):
            if not name.endswith(".rs"):
                continue
            full = os.path.join(root, name)
            rel_under_src = os.path.relpath(full, src_dir).replace("\\", "/")
            module = module_name(rel_under_src)
            if module not in MODULES:
                continue
            file_count += 1
            rel = f"src/kernel/src/{rel_under_src}"
            with open(full, "r", encoding="utf-8") as fh:
                raw_text = fh.read()
            clean = strip_comments_and_strings(raw_text)
            for ident in re.findall(r"\b(?:const|static)\s+(?:mut\s+)?([A-Z][A-Z0-9_]*)\s*:", clean):
                if ident.startswith("SYS_") or ident in errno_names:
                    violations.append(f"{rel}: duplicate ABI number {ident}; import snake_user_abi")
            edges, owned, asm_refs = scan_file(
                module, dir_parts_of(rel_under_src), raw_text, rel, violations
            )
            graph.setdefault(module, set()).update(edges)
            for sym in owned:
                symbol_owner.setdefault(sym, set()).add(module)
            file_records.append((module, rel, owned, asm_refs))

    for module, rel, owned, asm_refs in file_records:
        allowed = ALLOWED.get(module)
        for sym in sorted(asm_refs):
            if sym in owned or module in symbol_owner.get(sym, set()):
                continue
            owners = symbol_owner.get(sym, set()) - {module}
            for owner in sorted(owners):
                if (module, owner, sym) in ASM_CROSS_MODULE_WHITELIST:
                    continue
                violations.append(
                    f"{rel}: global_asm! references symbol `{sym}` defined in module `{owner}` "
                    "(cross-module assembly symbol dependency is forbidden; use a Rust interface)"
                )
                if allowed is not None and owner not in allowed:
                    violations.append(
                        f"{rel}: global_asm! symbol `{sym}` also violates layer edge {module} -> {owner}"
                    )
            if module == "arch" and not owners:
                violations.append(
                    f"{rel}: arch global_asm! references external/unowned symbol `{sym}` "
                    "(not defined in arch or whitelisted)"
                )

    violations = list(dict.fromkeys(violations))
    present = set(graph.keys())
    pruned = {m: {t for t in ts if t in present} for m, ts in graph.items()}
    cycle = find_cycle(pruned)
    if cycle:
        violations.append("dependency cycle: " + " -> ".join(cycle))

    edge_count = sum(len(ts) for ts in pruned.values())
    return violations, file_count, edge_count, len(present)


def selftest(repo_src):
    cases = [
        ("task/user.rs", lambda t: t + "\nuse crate::sys;\n", "task -> sys"),
        ("task/process.rs", lambda t: t + "\nuse crate::fs::runtime;\n", "task -> fs"),
        ("fs/runtime.rs", lambda t: t + "\nuse crate::sys;\n", "fs -> sys"),
        ("main.rs", lambda t: t + "\nconst SYS_READ: u64 = 6;\n", "duplicate ABI number SYS_READ"),
        ("main.rs", lambda t: t + "\nconst EFAULT: i32 = 14;\n", "duplicate ABI number EFAULT"),
        (
            "drivers/xhci/mod.rs",
            lambda t: t + "\nconst _: () = { let _ = super::super::ui::nonexistent_marker; };\n",
            "drivers -> ui",
        ),
        (
            "drivers/xhci/mod.rs",
            lambda t: t + "\nuse crate::fs as f;\nconst _: () = { let _ = f::runtime::nonexistent_marker; };\n",
            "drivers -> fs is not an allowed dependency",
        ),
        (
            "drivers/xhci/mod.rs",
            lambda t: t + "\nuse super::super::fs as f;\nconst _: () = { let _ = f::fat32::nonexistent_marker; };\n",
            "drivers -> fs is not an allowed dependency",
        ),
        (
            "drivers/xhci/mod.rs",
            lambda t: t + "\nuse crate::fs::runtime;\n",
            "drivers -> fs is not an allowed dependency",
        ),
        (
            "arch/cpu/idt.rs",
            lambda t: t + '\nglobal_asm!(r#"call snake_context_switch"#);\n',
            "snake_context_switch",
        ),
        (
            "arch/cpu/idt.rs",
            lambda t: t + '\nglobal_asm!(r#"mov rax, [rip + some_unowned_external]"#);\n',
            "some_unowned_external",
        ),
    ]
    with tempfile.TemporaryDirectory(prefix="snake-layers-selftest-") as tmp:
        tmp_root = os.path.join(tmp, "src", "kernel", "src")
        shutil.copytree(repo_src, tmp_root)
        base_v, *_ = run_guard(tmp_root)
        if base_v:
            print(f"[layers] selftest FAIL: baseline copy failed ({base_v[0]})")
            return 1
        rejected = 0
        for rel_p, mutate, marker in cases:
            target = os.path.join(tmp_root, rel_p)
            orig = pathlib.Path(target).read_text(encoding="utf-8")
            try:
                pathlib.Path(target).write_text(mutate(orig), encoding="utf-8")
                vs, *_ = run_guard(tmp_root)
            finally:
                pathlib.Path(target).write_text(orig, encoding="utf-8")
            if any(marker in v for v in vs):
                rejected += 1
            else:
                print(
                    f"[layers] selftest FAIL: {rel_p} mutation ({marker}) "
                    f"not rejected (violations={vs[:3]})"
                )
                return 1
    print(f"[layers] selftest ok: baseline passes, {rejected} negative cases rejected")
    return 0


def main(argv=None):
    parser = argparse.ArgumentParser(
        description=(
            "Layering guard for the SnakeOS-rs kernel module graph. Scans "
            "src/kernel/src for cross-module paths/imports, assembly symbol "
            "escapes and C-LAYER-1 dependency cycles."
        ),
        epilog="Exit code: 0 = ok, 1 = layering violations (or selftest failure).",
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
        help="copy the kernel sources to a temp dir and verify injected layering violations are rejected",
    )
    args = parser.parse_args(argv)
    root = os.path.abspath(args.root) if args.root else ROOT
    src_dir = os.path.join(root, "src", "kernel", "src")
    if args.selftest:
        return selftest(src_dir)

    violations, file_count, edge_count, mod_count = run_guard(src_dir, root)
    if violations:
        print(f"[layers] FAIL: {len(violations)} layering violation(s):")
        for v in violations:
            print("  " + v)
        return 1
    print(
        f"[layers] ok: {file_count} files, {mod_count} modules, {edge_count} edges, "
        "dependency table respected, graph is acyclic"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
