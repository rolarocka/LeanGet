#!/usr/bin/env python3
"""Regenerate the LeanGet app icons from resources/icons/app-icon.svg.

Outputs (the same files the repository shipped before, now derived from the
committed SVG master instead of undocumented binaries):
  extension/icons/icon-16.png, icon-48.png, icon-128.png
  resources/leanget.ico  (single 32x32 PNG frame, as before)

Stdlib only: parses the small SVG subset used by the master (filled rects,
optionally rounded, and stroked M/L/V paths with round caps), supersamples
signed-distance coverage, and writes PNG/ICO bytes directly. Run from the
repository root:  python3 packaging/gen_app_icons.py
"""

import math
import re
import struct
import sys
import xml.etree.ElementTree as ET
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SVG_PATH = ROOT / "resources" / "icons" / "app-icon.svg"
NS = "{http://www.w3.org/2000/svg}"


def hex_rgb(value):
    value = value.lstrip("#")
    return tuple(int(value[i:i + 2], 16) for i in (0, 2, 4))


def path_segments(d):
    """Yield ((x1, y1), (x2, y2)) for the M/L/V/H subset used in the master."""
    tokens = re.findall(r"[MLHV]|-?\d+(?:\.\d+)?", d)
    segments = []
    cmd, cur, i = None, None, 0

    def num():
        nonlocal i
        val = float(tokens[i])
        i += 1
        return val

    while i < len(tokens):
        if tokens[i] in "MLHV":
            cmd = tokens[i]
            i += 1
        if cmd == "M":
            cur = (num(), num())
            cmd = "L"
        elif cmd == "L":
            nxt = (num(), num())
            segments.append((cur, nxt))
            cur = nxt
        elif cmd == "V":
            nxt = (cur[0], num())
            segments.append((cur, nxt))
            cur = nxt
        elif cmd == "H":
            nxt = (num(), cur[1])
            segments.append((cur, nxt))
            cur = nxt
        else:  # pragma: no cover - master only uses the subset above
            raise ValueError(f"unsupported path command: {cmd!r}")
    return segments


def load_shapes():
    """Return (viewbox_size, [shape, ...]) in paint order.

    Shapes: ("rect", x, y, w, h, r, rgb) or ("stroke", [(p1, p2), ...], width, rgb).
    """
    tree = ET.parse(SVG_PATH)
    svg = tree.getroot()
    size = float(svg.get("viewBox").split()[2])
    shapes = []
    for el in svg:
        tag = el.tag.removeprefix(NS)
        if tag == "rect":
            w = float(el.get("width"))
            h = float(el.get("height"))
            shapes.append((
                "rect",
                float(el.get("x", 0)), float(el.get("y", 0)), w, h,
                float(el.get("rx", 0)), hex_rgb(el.get("fill")),
            ))
        elif tag == "path":
            shapes.append((
                "stroke", path_segments(el.get("d")),
                float(el.get("stroke-width")), hex_rgb(el.get("stroke")),
            ))
        # comments and anything else in the master are ignored
    return size, shapes


def dist_to_segment(px, py, x1, y1, x2, y2):
    dx, dy = x2 - x1, y2 - y1
    length_sq = dx * dx + dy * dy
    if length_sq == 0:
        return math.hypot(px - x1, py - y1)
    t = max(0.0, min(1.0, ((px - x1) * dx + (py - y1) * dy) / length_sq))
    return math.hypot(px - (x1 + t * dx), py - (y1 + t * dy))


def shape_sdf(shape, px, py):
    """Signed distance (negative inside) in master coordinates."""
    if shape[0] == "rect":
        _, x, y, w, h, r, _rgb = shape
        cx, cy = x + w / 2.0, y + h / 2.0
        qx = abs(px - cx) - (w / 2.0 - r)
        qy = abs(py - cy) - (h / 2.0 - r)
        outside = math.hypot(max(qx, 0.0), max(qy, 0.0))
        inside = min(max(qx, qy), 0.0)
        return outside + inside - r
    _, segments, width, _rgb = shape
    return min(dist_to_segment(px, py, x1, y1, x2, y2)
               for (x1, y1), (x2, y2) in segments) - width / 2.0


def render(size, shapes, out):
    """Render an `out`x`out` RGBA image (rows of bytes) with supersampling."""
    ss = 8 if out < 48 else 4
    scale = size / float(out * ss)  # master units per subpixel
    img = bytearray(out * out * 4)
    for oy in range(out):
        for ox in range(out):
            r_acc = g_acc = b_acc = 0.0
            for sy in range(ss):
                py = (oy * ss + sy + 0.5) * scale
                for sx in range(ss):
                    px = (ox * ss + sx + 0.5) * scale
                    red = green = blue = 0.0
                    for shape in shapes:
                        if shape_sdf(shape, px, py) <= 0.0:
                            rgb = shape[-1]
                            red, green, blue = rgb
                    r_acc += red
                    g_acc += green
                    b_acc += blue
            n = float(ss * ss)
            off = (oy * out + ox) * 4
            img[off] = round(r_acc / n)
            img[off + 1] = round(g_acc / n)
            img[off + 2] = round(b_acc / n)
            img[off + 3] = 255
    stride = out * 4
    return [bytes(img[y * stride:(y + 1) * stride]) for y in range(out)]


def png_bytes(rows, size):
    def chunk(kind, data):
        crc = zlib.crc32(kind + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", crc)

    raw = b"".join(b"\x00" + row for row in rows)
    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr)
            + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b""))


def ico_bytes(png32):
    header = struct.pack("<HHH", 0, 1, 1)
    entry = struct.pack("<BBBBHHII", 32, 32, 0, 0, 1, 32, len(png32), 22)
    return header + entry + png32


def main():
    size, shapes = load_shapes()
    outputs = []
    for px in (16, 48, 128):
        data = png_bytes(render(size, shapes, px), px)
        path = ROOT / "extension" / "icons" / f"icon-{px}.png"
        path.write_bytes(data)
        outputs.append((path, data))
    ico = ico_bytes(png_bytes(render(size, shapes, 32), 32))
    ico_path = ROOT / "resources" / "leanget.ico"
    ico_path.write_bytes(ico)
    outputs.append((ico_path, ico))
    for path, data in outputs:
        rel = path.relative_to(ROOT)
        print(f"{rel}: {len(data)} bytes sha256={__import__('hashlib').sha256(data).hexdigest()}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
