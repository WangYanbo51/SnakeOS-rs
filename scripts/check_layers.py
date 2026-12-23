#!/usr/bin/env python3
"""Layering guard for the SnakeOS-rs kernel module graph.

Scans every `.rs` file under `src/kernel/src` and extracts top-level module
references from:
  - `crate::<mod>` and `$crate::<mod>` paths (including macro bodies),
  - `crate::{...}` / `$crate::{...}` brace imports,
  - bare `use <mod>::...` imports at the crate root (`main.rs` style).

It then checks the real graph against the dependency table in
`docs/DESIGN.md` (C-LAYER-1) and rejects cycles, so the guard sees the
dependencies the compiler sees instead of only literal `crate::ui` grep hits.
It also rejects any `macro_rules!` body that expands to a module other than
the `log` base (macros must not smuggle a UI/serial/arch dependency into lower
layers), and restricts `drivers -> fs` to the `fs::block` interface.

Exit code 0 = ok, 1 = violations (printed one per line).
"""

import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = os.path.join(ROOT, "src", "kernel", "src")

# Top-level modules of the kernel crate.
MODULES = {
    "arch",
    "diag",
    "drivers",
    "entry",
    "error",
    "fs",
    "input",
    "kernel",
    "log",
    "main",
    "mm",
    "serial",
    "task",
    "ui",
}

# Allowed direct dependencies per module (docs/DESIGN.md C-LAYER-1).
# `None` means an assembly point (`main.rs`, `kernel.rs`) may reference every
# module.
ALLOWED = {
    "log": set(),
    "error": set(),
    "entry": set(),
    "arch": {"error", "log"},
    "mm": {"arch", "error", "log"},
    "task": {"arch", "mm", "error", "log"},
    "input": {"arch", "error", "log"},
    "fs": {"task", "error", "log"},
    "drivers": {"arch", "mm", "task", "input", "fs", "error", "log"},
    "serial": {"arch"},
    "diag": {"arch", "drivers", "input", "error", "log"},
    "ui": {"arch", "diag", "drivers", "error", "fs", "input", "mm", "task", "log"},
    "kernel": None,
    "main": None,
}


def strip_comments_and_strings(src):
    """Remove // and /* */ comments and string literals (incl. raw strings).

    Keeps newlines so line numbers stay usable for diagnostics.
    """
    out = []
    i = 0
    n = len(src)
    while i < n:
        c = src[i]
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
        if c == "r" and i + 1 < n and src[i + 1] in ('"', "#"):
            # Raw string r"..." / r#"..."# / br#"..."#.
            j = i + 1
            hashes = 0
            while j < n and src[j] == "#":
                hashes += 1
                j += 1
            if j < n and src[j] == '"':
                j += 1
                closing = '"' + "#" * hashes
                k = src.find(closing, j)
                if k < 0:
                    break
                out.append('""')
                out.extend("\n" for ch in src[j:k] if ch == "\n")
                i = k + len(closing)
                continue
        if c == '"':
            j = i + 1
            while j < n:
                if src[j] == "\\":
                    j += 2
                    continue
                if src[j] == '"':
                    j += 1
                    break
                if src[j] == "\n":
                    break
                j += 1
            out.append('""')
            out.extend("\n" for ch in src[i:j] if ch == "\n")
            i = j
            continue
        out.append(c)
        i += 1
    return "".join(out)


def line_of(text, pos):
    return text.count("\n", 0, pos) + 1


def module_name(relpath):
    parts = relpath.replace("\\", "/").split("/")
    if len(parts) == 1:
        return parts[0][:-3]  # main.rs -> main
    return parts[0]


def top_level_items(inner):
    """Split a brace-import list on top-level commas, return item heads."""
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


def matching_brace(text, open_idx):
    depth = 0
    for i in range(open_idx, len(text)):
        if text[i] == "{":
            depth += 1
        elif text[i] == "}":
            depth -= 1
            if depth == 0:
                return i
    return -1


def extract_edges(module, text, violations, relpath):
    edges = set()

    def add(target, pos):
        if target in MODULES and target != module:
            edges.add(target)
            allowed = ALLOWED.get(module)
            if allowed is not None and target not in allowed:
                violations.append(
                    f"{relpath}:{line_of(text, pos)}: {module} -> {target} is not an allowed dependency"
                )

    # crate::mod and $crate::mod (includes macro bodies).
    for m in re.finditer(r"\$?crate::\s*([A-Za-z_][A-Za-z0-9_]*)", text):
        add(m.group(1), m.start())

    # crate::{...} / $crate::{...} brace imports.
    for m in re.finditer(r"\$?crate::\s*\{", text):
        close = matching_brace(text, m.end() - 1)
        if close < 0:
            continue
        for head in top_level_items(text[m.end() : close]):
            add(head, m.start())

    # Bare `use mod::` / `use mod::{` (crate-root style, e.g. main.rs).
    for m in re.finditer(r"(?m)^\s*(?:pub\s+)?use\s+([a-z_][a-z0-9_]*)::", text):
        add(m.group(1), m.start())

    # drivers may only use the fs::block interface, not fs internals.
    if module == "drivers":
        for m in re.finditer(r"crate::fs::([A-Za-z_][A-Za-z0-9_]*)", text):
            if m.group(1) != "block":
                violations.append(
                    f"{relpath}:{line_of(text, m.start())}: drivers -> fs::{m.group(1)} (only fs::block is allowed)"
                )
        for m in re.finditer(r"crate::fs::\s*\{", text):
            close = matching_brace(text, m.end() - 1)
            if close < 0:
                continue
            for head in top_level_items(text[m.end() : close]):
                if head != "block":
                    violations.append(
                        f"{relpath}:{line_of(text, m.start())}: drivers -> fs::{head} (only fs::block is allowed)"
                    )

    # Macro definitions may only expand to the `log` base (plus other macros);
    # they must not smuggle a UI/serial/arch dependency into lower layers.
    for m in re.finditer(r"macro_rules!\s+[A-Za-z_][A-Za-z0-9_]*\s*\{", text):
        close = matching_brace(text, m.end() - 1)
        body = text[m.end() - 1 : close + 1] if close >= 0 else text[m.end() - 1 :]
        for ref in re.finditer(r"\$crate::\s*([A-Za-z_][A-Za-z0-9_]*)", body):
            target = ref.group(1)
            if target in MODULES and target != "log":
                violations.append(
                    f"{relpath}:{line_of(text, m.start())}: macro_rules! body expands to $crate::{target} (only $crate::log is allowed)"
                )

    return edges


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


def main():
    if not os.path.isdir(SRC):
        print(f"[layers] FAIL: source directory not found: {SRC}")
        return 1

    violations = []
    graph = {}
    file_count = 0
    for root, _dirs, files in os.walk(SRC):
        for name in files:
            if not name.endswith(".rs"):
                continue
            full = os.path.join(root, name)
            rel = os.path.relpath(full, ROOT).replace("\\", "/")
            module = module_name(os.path.relpath(full, SRC))
            if module not in MODULES:
                continue
            file_count += 1
            with open(full, "r", encoding="utf-8") as fh:
                text = strip_comments_and_strings(fh.read())
            edges = extract_edges(module, text, violations, rel)
            graph.setdefault(module, set()).update(edges)

    # Only modules that exist in the source tree take part in the cycle check.
    present = set(graph.keys())
    pruned = {m: {t for t in ts if t in present} for m, ts in graph.items()}
    cycle = find_cycle(pruned)
    if cycle:
        violations.append("dependency cycle: " + " -> ".join(cycle))

    if violations:
        print(f"[layers] FAIL: {len(violations)} layering violation(s):")
        for v in violations:
            print("  " + v)
        return 1

    edge_count = sum(len(ts) for ts in pruned.values())
    print(
        f"[layers] ok: {file_count} files, {len(present)} modules, {edge_count} edges, "
        "dependency table respected, graph is acyclic"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
