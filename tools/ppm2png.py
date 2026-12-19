#!/usr/bin/env python3
"""Minimal PPM (P6) -> PNG converter using only the standard library."""
import struct
import sys
import zlib


def read_ppm(path):
    data = open(path, "rb").read()
    # Parse header: P6 <w> <h> <maxval> <single whitespace> <raw RGB>
    idx = 0
    fields = []
    while len(fields) < 4:
        while data[idx:idx + 1].isspace():
            idx += 1
        if data[idx:idx + 1] == b"#":
            while data[idx:idx + 1] not in (b"\n", b""):
                idx += 1
            continue
        start = idx
        while not data[idx:idx + 1].isspace():
            idx += 1
        fields.append(data[start:idx])
    idx += 1  # exactly one whitespace byte after maxval
    magic, w, h, maxval = fields[0], int(fields[1]), int(fields[2]), int(fields[3])
    assert magic == b"P6" and maxval == 255, fields
    rgb = data[idx:idx + w * h * 3]
    assert len(rgb) == w * h * 3, (len(rgb), w, h)
    return w, h, rgb


def write_png(path, w, h, rgb):
    stride = w * 3
    raw = b"".join(b"\x00" + rgb[y * stride:(y + 1) * stride] for y in range(h))

    def chunk(tag, payload):
        c = struct.pack(">I", len(payload)) + tag + payload
        return c + struct.pack(">I", zlib.crc32(tag + payload) & 0xFFFFFFFF)

    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", struct.pack(">IIBBBBB", w, h, 8, 2, 0, 0, 0))
    png += chunk(b"IDAT", zlib.compress(raw, 9))
    png += chunk(b"IEND", b"")
    open(path, "wb").write(png)


def convert(src, dst):
    w, h, rgb = read_ppm(src)
    write_png(dst, w, h, rgb)
    return w, h


if __name__ == "__main__":
    w, h = convert(sys.argv[1], sys.argv[2])
    print(f"{sys.argv[2]}: {w}x{h}")
