#!/usr/bin/env python3
"""Render the Thunder Share app icon (same shape as theme::app_icon) to PNGs. Usage: make-icons.py OUTDIR"""
import os
import struct
import sys
import zlib


def render(size):
    n = float(size)
    s = n / 26.0
    c = n / 2.0
    bolt = [(c + x * s, c + y * s) for x, y in [(2, -9), (-5, 1.5), (-0.5, 1.5), (-2, 9), (5, -1.5), (0.5, -1.5)]]

    def in_poly(px, py):
        inside = False
        j = len(bolt) - 1
        for i in range(len(bolt)):
            xi, yi = bolt[i]
            xj, yj = bolt[j]
            if (yi > py) != (yj > py) and px < (xj - xi) * (py - yi) / (yj - yi) + xi:
                inside = not inside
            j = i
        return inside

    r = n * 0.22

    def in_rect(px, py):
        cx = min(max(px, r), n - r)
        cy = min(max(py, r), n - r)
        return (px - cx) ** 2 + (py - cy) ** 2 <= r * r

    blue = (0x25, 0x63, 0xEB)
    rows = []
    for y in range(size):
        row = bytearray([0])
        for x in range(size):
            cov = bc = 0
            for sy in (0.25, 0.75):
                for sx in (0.25, 0.75):
                    px, py = x + sx, y + sy
                    if in_rect(px, py):
                        cov += 1
                        if in_poly(px, py):
                            bc += 1
            t = bc / 4.0
            row += bytes(int(b * (1 - t) + 255 * t) for b in blue) + bytes([cov * 255 // 4])
        rows.append(bytes(row))
    raw = b"".join(rows)

    def chunk(t, b):
        return struct.pack(">I", len(b)) + t + b + struct.pack(">I", zlib.crc32(t + b) & 0xFFFFFFFF)

    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(raw, 9))
        + chunk(b"IEND", b"")
    )


if __name__ == "__main__":
    out = sys.argv[1]
    for sz in (32, 48, 64, 128, 256, 512):
        d = os.path.join(out, f"{sz}x{sz}", "apps")
        os.makedirs(d, exist_ok=True)
        with open(os.path.join(d, "thunder-share.png"), "wb") as f:
            f.write(render(sz))
    print("ok")
