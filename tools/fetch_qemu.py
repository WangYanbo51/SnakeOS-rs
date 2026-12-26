#!/usr/bin/env python3
"""Install portable QEMU (MSYS2 mingw64 build) into .tools/qemu.

Resolves the dependency closure from the MSYS2 `mingw64.db` repository index
(package names, filenames, dependencies, provides), downloads what is missing
from the TUNA mirror into a cache directory, and unpacks into
`.tools/qemu/mingw64/...`:

  - the qemu package itself: full `mingw64/` tree (exe, share/qemu firmware...),
  - every runtime dependency: only `mingw64/bin/*.dll`.

Usage: fetch_qemu.py <cache_dir> <mingw64.db> <seed_qemu_pkg.tar.zst>
"""
import argparse
import hashlib
import io
import os
import re
import shutil
import sys
import tarfile
import urllib.request

MIRROR = "https://mirrors.tuna.tsinghua.edu.cn/msys2/mingw/mingw64/"
PREFIX = "mingw-w64-x86_64-"
HERE = os.path.dirname(os.path.abspath(__file__))
PROJ = os.path.dirname(HERE)
DEST = os.path.join(PROJ, ".tools", "qemu")


def _zstd():
    try:
        import compression.zstd as zstd
    except ImportError as exc:
        raise SystemExit(
            "fetch_qemu.py needs Python 3.14+ (compression.zstd); run it with py -3.15"
        ) from exc
    return zstd


def parse_key_values(text):
    """Parse both `%KEY%` blocks (repo desc) and `key = value` (.PKGINFO)."""
    info, key = {}, None
    for line in text.splitlines():
        if line.startswith("%") and line.endswith("%") and len(line) > 2:
            key = line.strip("%")
            info[key] = []
        elif " = " in line and not line.startswith(" "):
            k, v = line.split(" = ", 1)
            info.setdefault(k, []).append(v.strip())
            key = None
        elif key and line.strip():
            info[key].append(line.strip())
    return info


def load_db(path):
    raw = _zstd().decompress(open(path, "rb").read())
    tf = tarfile.open(fileobj=io.BytesIO(raw))
    pkgs = {}
    for m in tf.getmembers():
        if not (m.isfile() and m.name.endswith("/desc")):
            continue
        info = parse_key_values(tf.extractfile(m).read().decode("utf-8", "replace"))
        name = (info.get("NAME") or [m.name.split("/")[0]])[0]
        pkgs[name] = {
            "filename": (info.get("FILENAME") or [""])[0],
            "sha256": (info.get("SHA256SUM") or [""])[0].strip().lower(),
            "depends": info.get("DEPENDS", []),
            "provides": info.get("PROVIDES", []),
        }
    return pkgs


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def norm(dep):
    return re.split(r"[<>=]", dep, 1)[0].strip()


def build_indexes(pkgs):
    by_short = {name[len(PREFIX):]: name for name in pkgs if name.startswith(PREFIX)}
    provides = {}
    for name, info in pkgs.items():
        for p in info["provides"]:
            provides.setdefault(norm(p), name)
            if p.startswith(PREFIX):
                provides.setdefault(norm(p)[len(PREFIX):], name)
    return by_short, provides


def resolve(dep, pkgs, by_short, provides):
    dep = norm(dep)
    if dep in pkgs:
        return dep
    short = dep[len(PREFIX):] if dep.startswith(PREFIX) else dep
    return by_short.get(short) or provides.get(short)


def download(fname, cache_dir, expected_sha256=""):
    path = os.path.join(cache_dir, fname)
    if os.path.exists(path) and os.path.getsize(path) > 1000:
        if not expected_sha256 or sha256_file(path) == expected_sha256:
            return path
        print(f"  cached {fname} failed SHA-256 check, re-downloading", flush=True)
    url = MIRROR + fname
    tmp = path + ".part"
    for _ in range(3):
        try:
            urllib.request.urlretrieve(url, tmp)
            if os.path.getsize(tmp) <= 1000:
                continue
            if expected_sha256:
                got = sha256_file(tmp)
                if got != expected_sha256:
                    print(f"  {fname}: SHA-256 mismatch (got {got}, want {expected_sha256})", flush=True)
                    continue
            os.replace(tmp, path)
            return path
        except Exception as e:  # noqa: BLE001
            print("  retry", fname, e, flush=True)
    raise RuntimeError("cannot download or verify " + fname)


def open_pkg(path):
    raw = _zstd().decompress(open(path, "rb").read())
    return tarfile.open(fileobj=io.BytesIO(raw))


def extract(path, only_dlls, dest=DEST):
    tf = open_pkg(path)
    for m in tf.getmembers():
        if not (m.isfile() and m.name.startswith("mingw64/")):
            continue
        if only_dlls and not (m.name.startswith("mingw64/bin/") and m.name.lower().endswith(".dll")):
            continue
        tf.extract(m, dest, filter="data")


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Install portable QEMU (MSYS2 mingw64 build) into .tools/qemu. "
            "Reads the MSYS2 mingw64.db package index, extracts the seed QEMU "
            f"package into {DEST} (replacing any existing installation!) and "
            "downloads/extracts the runtime dependency closure from the TUNA "
            "mirror into CACHE_DIR (packages cached by filename and SHA-256)."
        ),
        epilog="Requires Python 3.14+ (uses compression.zstd). Use py -3.15 on this machine.",
    )
    parser.add_argument("cache_dir", metavar="cache_dir", help="directory to cache downloaded .tar.zst packages")
    parser.add_argument("db_path", metavar="mingw64.db", help="MSYS2 mingw64 repository database (.db tar.zst index)")
    parser.add_argument("seed_path", metavar="seed_qemu_pkg.tar.zst", help="pre-downloaded mingw-w64-x86_64-qemu package archive")
    args = parser.parse_args(argv)
    cache_dir, db_path, seed_path = args.cache_dir, args.db_path, args.seed_path
    os.makedirs(cache_dir, exist_ok=True)

    pkgs = load_db(db_path)
    by_short, provides = build_indexes(pkgs)

    # Seed package: qemu itself.
    with open_pkg(seed_path) as seed_tf:
        seed_pk = parse_key_values(seed_tf.extractfile(".PKGINFO").read().decode("utf-8", "replace"))
    seed_deps = seed_pk.get("depend", [])

    print(f"[qemu] seed sha256: {sha256_file(seed_path)}  ({os.path.basename(seed_path)})", flush=True)
    if os.path.isdir(DEST):
        shutil.rmtree(DEST)
    extract(seed_path, only_dlls=False, dest=DEST)
    print(f"[qemu] extracted seed package ({os.path.basename(seed_path)})", flush=True)

    seen = set()
    queue = list(seed_deps)
    failed = []
    count = 0
    total = 0
    while queue:
        dep = queue.pop(0)
        name = resolve(dep, pkgs, by_short, provides)
        if name is None:
            failed.append(dep)
            continue
        if name in seen:
            continue
        seen.add(name)
        info = pkgs[name]
        fname = info["filename"]
        if not fname:
            failed.append(dep)
            continue
        path = download(fname, cache_dir, info.get("sha256", ""))
        if not info.get("sha256"):
            print(f"  warning: {name} has no SHA256SUM in the repository index", flush=True)
        extract(path, only_dlls=True, dest=DEST)
        count += 1
        total += os.path.getsize(path)
        queue.extend(info["depends"])
        if count % 20 == 0:
            print(f"[qemu] {count} packages resolved, {total / 1048576:.0f} MiB cached", flush=True)

    print(f"[qemu] done: {count} dependency packages ({total / 1048576:.1f} MiB)", flush=True)
    # Unresolved tokens are usually virtual feature names (e.g. libsharpyuv is a
    # separate option of libwebp); report them, they are not fatal.
    print("[qemu] unresolved tokens:", ", ".join(sorted(set(failed))) or "(none)", flush=True)
    return 0


if __name__ == "__main__":
    sys.exit(main())
