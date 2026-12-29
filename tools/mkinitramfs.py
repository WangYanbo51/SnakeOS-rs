#!/usr/bin/env python3
"""Build an uncompressed cpio `newc` initramfs archive (pure Python).

The format is the SVR4 `070701` newc variant (110-byte ASCII header, 4-byte
alignment for names and data, `TRAILER!!!` terminator, zero padding to a
512-byte boundary). Only directories and regular files are emitted; paths are
relative with no `..`, `.` or empty components. Packing is deterministic for
identical inputs (sorted component order, ino 1..N, uid/gid/mtime/check = 0).

CLI: python tools/mkinitramfs.py OUT [--user-dir DIR] [--accounts FILE]
"""
import argparse
import os
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))

MAGIC = b"070701"
HEADER_SIZE = 110
TRAILER = "TRAILER!!!"
MAX_SIZE = 32 * 1024 * 1024  # keep in sync with boot-abi INITRD_MAX_SIZE
MAX_PATH = 1024
MAX_NAME = 255
INITRAMFS_HELLO = b"Hello from initramfs root!\n"


def _clean_rel(path: str) -> str:
    rel = path[1:] if path.startswith("/") else path
    parts = rel.split("/") if rel else []
    if (not parts or len(rel.encode("utf-8")) >= MAX_PATH
            or any(p in ("", ".", "..") or "\0" in p or len(p.encode("utf-8")) > MAX_NAME for p in parts)):
        raise ValueError(f"unsafe initramfs path: {path!r}")
    return "/".join(parts)


def _record(ino: int, mode: int, nlink: int, name: str, data: bytes) -> bytes:
    name_bytes = name.encode("utf-8") + b"\x00"
    fields = (
        ino, mode, 0, 0, nlink, 0, len(data), 0, 0, 0, 0, len(name_bytes), 0,
    )
    hdr = MAGIC + "".join(f"{v:08x}" for v in fields).encode("ascii")
    assert len(hdr) == HEADER_SIZE
    out = bytearray(hdr + name_bytes)
    out += b"\x00" * ((-len(out)) % 4)
    out += data
    out += b"\x00" * ((-len(out)) % 4)
    return bytes(out)


def build(entries: dict) -> bytes:
    """Build an archive from `{path: bytes}` (files) and `{path: None}` (dirs).

    Parent directories of every file are created implicitly. Leading slashes
    on input keys are accepted; stored names never start with `/`.
    """
    nodes = {}
    for key, value in entries.items():
        rel = _clean_rel(key)
        parts = rel.split("/")
        for i in range(1, len(parts)):
            parent = "/".join(parts[:i])
            if nodes.get(parent) is not None:
                raise ValueError(f"file is parent of another entry: {parent!r}")
            nodes.setdefault(parent, None)
        if value is None and nodes.get(rel) is not None:
            raise ValueError(f"directory entry overrides file: {rel!r}")
        if value is not None and rel in nodes and nodes[rel] is None:
            if any(p != rel and p.startswith(rel + "/") for p in nodes):
                raise ValueError(f"file overrides directory with children: {rel!r}")
        nodes[rel] = value

    out = bytearray()
    # Component-tuple sort puts every ancestor before its descendants.
    for ino, rel in enumerate(sorted(nodes, key=lambda p: tuple(p.split("/"))), start=1):
        value = nodes[rel]
        if value is None:
            out += _record(ino, 0o040755, 2, rel, b"")
        else:
            data = bytes(value)
            out += _record(ino, 0o100755, 1, rel, data)
    out += _record(0, 0, 1, TRAILER, b"")
    out += b"\x00" * ((-len(out)) % 512)
    if len(out) > MAX_SIZE:
        raise ValueError(f"initramfs exceeds {MAX_SIZE} bytes ({len(out)})")
    return bytes(out)


def parse(data: bytes) -> dict:
    """Independent strict Python reader returning `{path: bytes|None}`.

    Used by the packer self-check and fixture guard; raises ValueError on any
    malformed, truncated, unsafe or non-`newc` input.
    """
    if len(data) > MAX_SIZE:
        raise ValueError("initramfs too large")
    pos = 0
    result = {}
    while True:
        if pos + HEADER_SIZE > len(data):
            raise ValueError("truncated header / missing trailer")
        hdr = data[pos:pos + HEADER_SIZE]
        if hdr[:6] != MAGIC:
            raise ValueError("bad magic")
        try:
            fields = [int(hdr[6 + i * 8:14 + i * 8], 16) for i in range(13)]
        except ValueError as exc:
            raise ValueError("non-hex header field") from exc
        if any(c not in b"0123456789abcdefABCDEF" for c in hdr[6:110]):
            raise ValueError("non-hex header character")
        mode, filesize, namesize, check = fields[1], fields[6], fields[11], fields[12]
        if check != 0 or namesize < 2:
            raise ValueError("bad check or namesize")
        pos += HEADER_SIZE
        if pos + namesize > len(data):
            raise ValueError("truncated name")
        raw_name = data[pos:pos + namesize]
        if raw_name[-1] != 0 or b"\x00" in raw_name[:-1]:
            raise ValueError("bad name terminator")
        name = raw_name[:-1].decode("utf-8")
        pos = (pos + namesize + 3) & ~3
        end = pos + filesize
        if end > len(data):
            raise ValueError("truncated file data")
        body = data[pos:end]
        pos = (end + 3) & ~3
        if pos > len(data):
            raise ValueError("unterminated alignment padding")
        if name == TRAILER:
            if any(data[pos:]):
                raise ValueError("non-zero data after trailer")
            return result
        # Stored names are strictly relative; parse() never normalizes them.
        parts = name.split("/")
        if (not name or name.startswith("/") or name.endswith("/")
                or len(name.encode("utf-8")) >= MAX_PATH
                or any(p in ("", ".", "..") or "\0" in p or len(p.encode("utf-8")) > MAX_NAME for p in parts)):
            raise ValueError(f"unsafe initramfs path: {name!r}")
        rel = name
        if rel in result:
            raise ValueError("duplicate path")
        if mode & 0o170000 == 0o040000 and filesize == 0:
            result[rel] = None
        elif mode & 0o170000 == 0o100000:
            result[rel] = body
        else:
            raise ValueError(f"unsupported mode {mode:#o} or nonzero dir size")


def default_entries(user_dir: str = None, accounts=None) -> dict:
    """Production initramfs contents from staged `mkuser.py --build` ELFs."""
    user_dir = user_dir or os.path.join(ROOT, "build", "user")
    required = {
        "init": "INITD.ELF" if accounts is None else "LOGIN.ELF",
        "BIN/SH.ELF": "SH.ELF",
        "BIN/SNAKE.ELF": "SNAKE.ELF",
        "BIN/GFXTEST.ELF": "GFXTEST.ELF",
        "BIN/MYAPP.ELF": "MYAPP.ELF",
        # Friendly greeting name in the shell; runs the small greeting ELF.
        "BIN/HELLO.ELF": "MYAPP.ELF",
    }
    import mkuser
    required.update({f"BIN/{name}": name for name in mkuser.TOOL_ELFS})
    entries = {"HELLO.TXT": INITRAMFS_HELLO,
               "docs-\u6587\u6863/Readme-\u8bf4\u660e.txt": b"UTF-8 path OK\n",
               "UTF8.TXT": "\u4f60\u597d\uff0cSnakeOS\uff01\n\u4e2d\u6587\u663e\u793a\u6d4b\u8bd5 ABC 123\n".encode()}
    for name in ("SnakeCJK.bin", "SnakeCJK-LICENSE.txt"):
        with open(os.path.join(ROOT, "tools", "fonts", name), "rb") as f:
            entries["share/fonts/" + name] = f.read()
    for dest, src_name in required.items():
        src = os.path.join(user_dir, src_name)
        with open(src, "rb") as f:
            entries[dest] = f.read()
    if accounts is not None:
        import mkaccounts
        entries[".accounts"] = mkaccounts.validate(accounts)
    return entries


def selftest() -> None:
    sample = {
        "BIN/HELLO.ELF": b"\x7fELF\x00\xffbinary",
        "HELLO.TXT": b"hi\n",
        "etc": None,
        "etc/motd": b"welcome\n",
    }
    blob = build(sample)
    assert len(blob) % 512 == 0
    assert parse(blob) == sample | {"BIN": None}
    # Determinism: insertion order must not change output bytes.
    reordered = dict(reversed(list(sample.items())))
    assert build(reordered) == blob
    # Golden header spot-check: first record is directory BIN (0o040755).
    assert blob[:6] == MAGIC
    mode_hex = blob[14:22].decode("ascii")
    assert int(mode_hex, 16) == 0o040755, mode_hex

    try:
        build({"a": b"file", "a/b": b"child"})
    except ValueError:
        pass
    else:
        raise AssertionError("file must not override a directory with children")

    bad_cases = [
        blob[:100],
        b"garbage",
    ]
    bad_magic = bytearray(blob)
    bad_magic[:6] = b"070702"
    bad_cases.append(bytes(bad_magic))
    bad_hex = bytearray(blob)
    bad_hex[14] = ord("g")
    bad_cases.append(bytes(bad_hex))
    # Craft unsafe names directly at the raw record level.
    for unsafe_name in ("../evil", "/abs", "a//b"):
        raw = bytearray(_record(1, 0o100755, 1, unsafe_name, b"x"))
        raw += _record(0, 0, 1, TRAILER, b"")
        raw += b"\x00" * ((-len(raw)) % 512)
        bad_cases.append(bytes(raw))
    tail_dirty = bytearray(blob)
    tail_dirty[-1] = 1
    bad_cases.append(bytes(tail_dirty))
    for case in bad_cases:
        try:
            parse(bytes(case))
        except (ValueError, UnicodeDecodeError):
            continue
        raise AssertionError("mkinitramfs selftest accepted malformed archive")


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(
        description=(
            "Build a deterministic uncompressed cpio newc initramfs. Contains "
            "/init, shell/utilities from the staged user build, text samples "
            "and fonts; read back and verified before writing."
        ),
    )
    parser.add_argument(
        "out",
        nargs="?",
        metavar="OUT",
        default=None,
        help="output initramfs image path (required unless --selftest is given)",
    )
    parser.add_argument(
        "--user-dir",
        metavar="DIR",
        default=None,
        help="directory of user ELFs staged by mkuser.py (default: build/user)",
    )
    parser.add_argument(
        "--selftest",
        action="store_true",
        help="run in-memory roundtrip and malformed-archive rejection tests and exit",
    )
    parser.add_argument("--accounts", help="select login init and embed this verifier database")
    args = parser.parse_args(argv)
    if args.selftest:
        selftest()
        print("mkinitramfs: selftest ok")
        return 0
    if not args.out:
        parser.error("OUT is required unless --selftest is given")
    out = args.out
    user_dir = args.user_dir
    os.makedirs(os.path.dirname(os.path.abspath(out)), exist_ok=True)
    accounts = None
    if args.accounts is not None:
        with open(args.accounts, "rb") as f:
            accounts = f.read(105)
    data = build(default_entries(user_dir, accounts))
    parsed = parse(data)
    if "init" not in parsed or "BIN/SH.ELF" not in parsed:
        raise RuntimeError("initramfs verification failed")
    with open(out, "wb") as f:
        f.write(data)
    print(f"mkinitramfs: {out} ({len(data)} bytes, {len(parsed)} entries)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
