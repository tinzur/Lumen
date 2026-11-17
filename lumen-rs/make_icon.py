#!/usr/bin/env python3
"""Generate Lumen.icns for the app bundle.

macOS shows the Dock / Applications icon from CFBundleIconFile. The bundle had
no .icns at all, so Finder and the Dock fell back to the generic application
icon while the menu bar had a proper template bulb -- the two never matched.

The icon is drawn here rather than checked in as a binary so it stays in step
with the menu bar glyph: same bulb, same proportions, same warm accent. It is
rendered as a rounded-square app tile (the macOS convention) with the bulb
knocked out in white, on a warm gradient.

Both appearances are covered by one image: the tile is a filled shape with its
own background, so it reads correctly on a light or a dark Dock without needing
a separate dark variant. macOS only uses a dark variant for template images,
which is what the menu bar icon already is.

Usage:  python3 make_icon.py [output.icns]
"""

import math
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import zlib

# The sizes macOS asks for in an .iconset. 16 and 32 are for the menu bar and
# small list views; 512@2x is the Dock and Finder large view.
ICONSET_SIZES = [16, 32, 64, 128, 256, 512, 1024]

# Warm amber, matching --accent in the popover.
ACCENT = (233, 162, 59)
ACCENT_DEEP = (196, 122, 26)


def _lerp(a, b, t):
    return a + (b - a) * t


def _rounded_rect_alpha(x, y, size, radius, inset):
    """Coverage of a rounded square at (x, y), antialiased at the edge."""
    left = inset
    right = size - inset
    if x < left or x > right or y < left or y > right:
        return 0.0
    # Distance into the corner region, if we are in one.
    cx = min(max(x, left + radius), right - radius)
    cy = min(max(y, left + radius), right - radius)
    dx = x - cx
    dy = y - cy
    dist = math.hypot(dx, dy)
    if dist <= radius - 0.5:
        return 1.0
    if dist >= radius + 0.5:
        return 0.0
    return radius + 0.5 - dist


def _bulb_coverage(x, y, size):
    """The bulb glyph: a filled head plus a screw base, as white coverage.

    Each part is evaluated independently and the strongest coverage wins. An
    earlier version returned as soon as the head matched, so the head's
    antialiased rim (partial coverage) beat the neck's full coverage and left a
    faint seam line across the bottom of the bulb.

    At 16-32px the detailed silhouette collapses into a white blob, so small
    sizes use a simplified glyph: a bigger head, a shorter neck and a wider
    base with a visible gap, which is what keeps it legible in the Applications
    list and a small Dock.
    """
    small = size <= 32
    cx = size * 0.5
    if small:
        head_cy = size * 0.40
        head_r = size * 0.235
    else:
        head_cy = size * 0.415
        head_r = size * 0.185
    best = 0.0

    # Head.
    d = math.hypot(x - cx, y - head_cy)
    if d <= head_r - 0.5:
        best = 1.0
    elif d < head_r + 0.5:
        best = max(best, head_r + 0.5 - d)

    # Neck: starts inside the head and tapers into the base.
    if small:
        neck_top = head_cy + head_r * 0.62
        neck_bottom = size * 0.615
        neck_end_half = head_r * 0.42
    else:
        neck_top = head_cy + head_r * 0.30
        neck_bottom = size * 0.645
        neck_end_half = head_r * 0.34
    if neck_top <= y <= neck_bottom:
        chord = math.sqrt(max(head_r * head_r - (neck_top - head_cy) ** 2, 0.0))
        t = (y - neck_top) / max(neck_bottom - neck_top, 1e-6)
        half = chord + (neck_end_half - chord) * t
        dx = abs(x - cx)
        if dx <= half - 0.5:
            best = 1.0
        elif dx < half + 0.5:
            best = max(best, half + 0.5 - dx)

    # Base: two bars, each overlapping the one above so the silhouette is
    # continuous rather than stacked blocks.
    if small:
        # One solid base bar, clearly separated from the head, instead of two
        # thin bars that vanish at this scale.
        base_bars = ((size * 0.645, size * 0.735, head_r * 0.62),)
    else:
        base_bars = (
            (size * 0.634, size * 0.688, head_r * 0.50),
            (size * 0.680, size * 0.732, head_r * 0.36),
        )
    for (top, bottom, half) in base_bars:
        if top <= y <= bottom:
            dx = abs(x - cx)
            if dx <= half - 0.5:
                best = 1.0
            elif dx < half + 0.5:
                best = max(best, half + 0.5 - dx)

    return best


def render(size):
    """RGBA bytes for one square icon at `size` px, premultiplied off."""
    inset = size * 0.055
    radius = size * 0.225
    px = bytearray()
    for y in range(size):
        for x in range(size):
            fx = x + 0.5
            fy = y + 0.5
            tile = _rounded_rect_alpha(fx, fy, size, radius, inset)
            if tile <= 0:
                px += b"\x00\x00\x00\x00"
                continue
            # Diagonal gradient, deep amber at the top-left to accent at the
            # bottom-right, so the tile has some depth without a bevel.
            t = (fx / size) * 0.5 + (fy / size) * 0.5
            r = int(_lerp(ACCENT_DEEP[0], ACCENT[0], t))
            g = int(_lerp(ACCENT_DEEP[1], ACCENT[1], t))
            b = int(_lerp(ACCENT_DEEP[2], ACCENT[2], t))
            # Knock the bulb out in white.
            bulb = _bulb_coverage(fx, fy, size)
            if bulb > 0:
                r = int(_lerp(r, 255, bulb))
                g = int(_lerp(g, 255, bulb))
                b = int(_lerp(b, 255, bulb))
            a = int(round(tile * 255))
            px += bytes((r, g, b, a))
    return bytes(px)


def write_png(path, size, rgba):
    """Minimal PNG writer: no third-party imaging library needed."""
    raw = bytearray()
    stride = size * 4
    for y in range(size):
        raw.append(0)  # filter type 0 (None)
        raw += rgba[y * stride : (y + 1) * stride]

    def chunk(tag, data):
        out = struct.pack(">I", len(data)) + tag + data
        return out + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    png = b"\x89PNG\r\n\x1a\n"
    png += chunk(b"IHDR", ihdr)
    png += chunk(b"IDAT", zlib.compress(bytes(raw), 9))
    png += chunk(b"IEND", b"")
    with open(path, "wb") as f:
        f.write(png)


def main():
    here = os.path.dirname(os.path.abspath(__file__))
    out = sys.argv[1] if len(sys.argv) > 1 else os.path.join(here, "Lumen.icns")

    tmp = tempfile.mkdtemp(prefix="lumen-iconset-")
    iconset = os.path.join(tmp, "Lumen.iconset")
    os.makedirs(iconset)

    try:
        for size in ICONSET_SIZES:
            rgba = render(size)
            # iconutil expects the exact names it documents.
            if size <= 512:
                write_png(os.path.join(iconset, f"icon_{size}x{size}.png"), size, rgba)
            if size >= 32:
                half = size // 2
                write_png(
                    os.path.join(iconset, f"icon_{half}x{half}@2x.png"),
                    size,
                    rgba,
                )
        subprocess.run(
            ["iconutil", "-c", "icns", iconset, "-o", out],
            check=True,
            capture_output=True,
        )
    finally:
        shutil.rmtree(tmp, ignore_errors=True)

    print(f"wrote {out} ({os.path.getsize(out)} bytes)")


if __name__ == "__main__":
    main()
