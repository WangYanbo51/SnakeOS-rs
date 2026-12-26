"""Regenerate Snake CJK from the official Unifont 16.0.04 .hex.gz.
Source: https://unifoundry.com/pub/unifont/unifont-16.0.04/font-builds/unifont-16.0.04.hex.gz
Usage: python tools/gen_cjk.py build/unifont.hex.gz
The output and its license are committed for offline builds.
"""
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


if __name__ == "__main__":
    target = Path(__file__).parent / "fonts" / "SnakeCJK.bin"
    target.write_bytes(generate(Path(sys.argv[1]).read_bytes()))
