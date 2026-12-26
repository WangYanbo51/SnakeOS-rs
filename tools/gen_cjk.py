"""Regenerate Snake CJK from the official Unifont 16.0.04 .hex.gz.
Source: https://unifoundry.com/pub/unifont/unifont-16.0.04/font-builds/unifont-16.0.04.hex.gz
Usage: python tools/gen_cjk.py build/unifont.hex.gz
The output and its license are committed for offline builds.
"""
import argparse
import gzip
import hashlib
from pathlib import Path
import sys

SHA256 = "f9c8c7802453f47be02677176aeac2342ee96d354fad7a26cedcce48e68e1d9f"
RANGES = [(0x3000, 0xA000), (0xFF01, 0xFF61), (0xFFE0, 0xFFE7)]


def generate(source):
    if hashlib.sha256(source).hexdigest() != SHA256:
        raise ValueError("expected Unifont 16.0.04 hex.gz")
    glyphs = {}
    for line in gzip.decompress(source).splitlines():
        code, bitmap = line.split(b":")
        glyphs[int(code, 16)] = bytes.fromhex(bitmap.decode("ascii"))
    result = bytearray()
    for start, end in RANGES:
        for code in range(start, end):
            bitmap = glyphs[code]
            if len(bitmap) == 16:
                bitmap = b"".join((b << 4).to_bytes(2, "big") for b in bitmap)
            if len(bitmap) != 32:
                raise ValueError(hex(code))
            result.extend(bitmap)
    return result


def main(argv=None) -> int:
    target = Path(__file__).parent / "fonts" / "SnakeCJK.bin"
    parser = argparse.ArgumentParser(
        description=(
            "Regenerate SnakeCJK.bin (U+3000..U+9FFF, U+FF01..U+FF60, "
            "U+FFE0..U+FFE6, 16x16 bitmaps) from the official Unifont 16.0.04 "
            f".hex.gz. Output is written to {target} and committed for offline builds."
        )
    )
    parser.add_argument(
        "source",
        metavar="unifont-16.0.04.hex.gz",
        help=f"input Unifont .hex.gz (must match pinned SHA-256 {SHA256[:16]}...)",
    )
    args = parser.parse_args(argv)
    target.write_bytes(generate(Path(args.source).read_bytes()))
    return 0


if __name__ == "__main__":
    sys.exit(main())
