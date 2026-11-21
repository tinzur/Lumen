#!/usr/bin/env python3
"""Generate Lumen's app icon artwork.

Two artefacts are produced so the icon is right everywhere macOS shows it:

* ``Lumen.icns`` / ``Lumen-Dark.icns`` -- the legacy icon set. Finder and
  Dock use these on macOS 15 and earlier, and the first one is also the
  fallback on macOS 26+ when no asset catalog is present.
* ``Lumen.icon`` -- an Icon Composer bundle (the macOS 26 "Liquid Glass"
  format) holding a light and a dark appearance. When compiled to
  ``Assets.car`` by ``actool`` and referenced through ``CFBundleIconName``,
  the Finder, Launchpad, Dock and Applications list automatically pick the
  variant that matches the current light/dark system appearance instead of
  leaving a white tile behind in dark mode.

The artwork is drawn here rather than checked in as a binary so it stays in
step with the menu bar glyph (``src/icon.rs``): same bulb, same proportions,
same warm accent. The menu bar icon is a template mask that AppKit recolours;
the app icon is a rounded-square tile with its own light/dark background.

Usage:
    python3 make_icon.py [--icns PATH] [--dark-icns PATH] [--icon-bundle DIR]

With no arguments it writes all three next to this script.
"""

import math
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import zlib

# ---- palette ---------------------------------------------------------------

# Light appearance: warm amber, matching --accent in the popover.
ACCENT_DEEP = (196, 122, 26)
ACCENT = (233, 162, 59)

# Dark appearance: an espresso tile, so the icon sits naturally in a dark
# Dock instead of glowing like a white square. The bulb itself stays warm
# white, which keeps the two appearances recognisably the same icon.
DARK_DEEP = (30, 25, 20)
DARK = (58, 44, 30)

BULB_LIGHT = (255, 255, 255)
BULB_DARK = (255, 246, 228)

# Soft amber halo around the bulb. Invisible against the amber light tile,
# it reads as "lit" on the dark tile.
GLOW = (255, 180, 80)

BASE_SIZE = 1024
ICONSET_SIZES = [16, 32, 64, 128, 256, 512, 1024]


def _lerp(a, b, t):
    return a + (b - a) * t


def _rounded_rect_alpha(x, y, size, radius, inset):
    """Coverage of a rounded square at (x, y), antialiased at the edge."""
    left = inset
    right = size - inset
    if x < left or x > right or y < left or y > right:
        return 0.0
    cx = min(max(x, left + radius), right - radius)
    cy = min(max(y, left + radius), right - radius)
    dist = math.hypot(x - cx, y - cy)
    if dist <= radius - 0.5:
        return 1.0
    if dist >= radius + 0.5:
        return 0.0
    return radius + 0.5 - dist


def _bulb_coverage(x, y, size):
    """The bulb glyph: a filled head plus a screw base, as white coverage.

    Each part is evaluated independently and the strongest coverage wins so
    the antialiased rim of the head never cuts a seam across the neck.

    At 16-32px the detailed silhouette collapses into a white blob, so small
    sizes use a simplified glyph: a bigger head, a shorter neck and a wider
    base with a visible gap, which keeps it legible in the Applications list
    and a small Dock.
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


def _glow_coverage(x, y, size):
    """Soft halo behind the bulb, 0..1."""
    cx = size * 0.5
    cy = size * 0.44
    r = math.hypot(x - cx, y - cy) / (size * 0.30)
    if r >= 1.0:
        return 0.0
    # Smooth falloff; squared keeps the core soft rather than a hard disc.
    return (1.0 - r) ** 2 * 0.55


def render_tile(size, dark=False):
    """RGBA bytes for the full rounded-square app tile at `size` px."""
    inset = size * 0.055
    radius = size * 0.225
    deep = DARK_DEEP if dark else ACCENT_DEEP
    top = DARK if dark else ACCENT
    bulb_rgb = BULB_DARK if dark else BULB_LIGHT
    px = bytearray()
    for y in range(size):
        for x in range(size):
            fx = x + 0.5
            fy = y + 0.5
            tile = _rounded_rect_alpha(fx, fy, size, radius, inset)
            if tile <= 0:
                px += b"\x00\x00\x00\x00"
                continue
            # Diagonal gradient, deep at the top-left to brighter at the
            # bottom-right, so the tile has some depth without a bevel.
            t = (fx / size) * 0.5 + (fy / size) * 0.5
            r = int(_lerp(deep[0], top[0], t))
            g = int(_lerp(deep[1], top[1], t))
            b = int(_lerp(deep[2], top[2], t))

            # Warm halo (visible only where the tile is dark).
            glow = _glow_coverage(fx, fy, size) * (1.0 if dark else 0.0)
            if glow > 0:
                r = int(_lerp(r, GLOW[0], glow))
                g = int(_lerp(g, GLOW[1], glow))
                b = int(_lerp(b, GLOW[2], glow))

            # Knock the bulb out in warm white.
            bulb = _bulb_coverage(fx, fy, size)
            if bulb > 0:
                r = int(_lerp(r, bulb_rgb[0], bulb))
                g = int(_lerp(g, bulb_rgb[1], bulb))
                b = int(_lerp(b, bulb_rgb[2], bulb))

            a = int(round(tile * 255))
            px += bytes((r, g, b, a))
    return bytes(px)


def render_glyph(size):
    """RGBA bytes for the transparent bulb layer used by the .icon bundle.

    Full-bleed canvas, no tile: macOS clips the layer to its own squircle and
    supplies the background fill from icon.json.
    """
    px = bytearray()
    for y in range(size):
        for x in range(size):
            fx = x + 0.5
            fy = y + 0.5
            glow = _glow_coverage(fx, fy, size)
            bulb = _bulb_coverage(fx, fy, size)
            # Halo behind the glyph, then the solid bulb on top.
            r = int(_lerp(0, GLOW[0], glow))
            g = int(_lerp(0, GLOW[1], glow))
            b = int(_lerp(0, GLOW[2], glow))
            a = glow * 0.45
            if bulb > 0:
                r = int(_lerp(r, BULB_DARK[0], bulb))
                g = int(_lerp(g, BULB_DARK[1], bulb))
                b = int(_lerp(b, BULB_DARK[2], bulb))
                a = max(a, bulb)
            px += bytes((r, g, b, int(round(a * 255))))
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


def _resize(src, size, dest):
    subprocess.run(
        ["sips", "-z", str(size), str(size), src, "--out", dest],
        check=True,
        capture_output=True,
    )


def write_icns(out, master_png):
    """Build an .icns from the 1024px master using iconutil's names."""
    tmp = tempfile.mkdtemp(prefix="lumen-iconset-")
    iconset = os.path.join(tmp, "Lumen.iconset")
    os.makedirs(iconset)
    try:
        for size in ICONSET_SIZES:
            if size <= 512:
                _resize(master_png, size,
                        os.path.join(iconset, f"icon_{size}x{size}.png"))
            if size >= 32:
                half = size // 2
                _resize(master_png, size,
                        os.path.join(iconset, f"icon_{half}x{half}@2x.png"))
        subprocess.run(
            ["iconutil", "-c", "icns", iconset, "-o", out],
            check=True,
            capture_output=True,
        )
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def write_icon_bundle(bundle_dir, glyph_png):
    """Write an Icon Composer .icon bundle with light and dark appearances.

    The fill carries the tile colour; the bulb is a separate transparent
    layer, so the two appearances share one glyph and only the background
    changes. The layer keeps the system Liquid Glass material, with specular
    highlights, translucency and a neutral shadow enabled. ``actool`` compiles
    this to Assets.car (macOS 26+).
    """
    assets = os.path.join(bundle_dir, "Assets")
    os.makedirs(assets, exist_ok=True)
    shutil.copyfile(glyph_png, os.path.join(assets, "LumenBulb.png"))

    def gradient(deep, top):
        return {
            "linear-gradient": [f"srgb:{deep[0] / 255:.4f},{deep[1] / 255:.4f},"
                                f"{deep[2] / 255:.4f},1.0",
                                f"srgb:{top[0] / 255:.4f},{top[1] / 255:.4f},"
                                f"{top[2] / 255:.4f},1.0"],
            "orientation": [0.0, 0.0, 1.0, 1.0],
        }

    icon = {
        "fill": gradient(ACCENT_DEEP, ACCENT),
        "fill-specializations": [
            {"appearance": "dark", "value": gradient(DARK_DEEP, DARK)},
        ],
        "groups": [
            {
                "name": "Lumen",
                "layers": [
                    {
                        "image-name": "LumenBulb.png",
                        "name": "Bulb",
                        "glass": True,
                    }
                ],
                "shadow": {"kind": "neutral", "opacity": 0.5},
                "specular": True,
                "translucency": {"enabled": True, "value": 0.5},
            }
        ],
        "supported-platforms": {"squares": ["macOS"]},
    }

    import json

    with open(os.path.join(bundle_dir, "icon.json"), "w") as f:
        json.dump(icon, f, indent=2)
        f.write("\n")


def main():
    here = os.path.dirname(os.path.abspath(__file__))
    args = sys.argv[1:]
    paths = {
        "icns": os.path.join(here, "Lumen.icns"),
        "dark_icns": os.path.join(here, "Lumen-Dark.icns"),
        "icon_bundle": os.path.join(here, "Lumen.icon"),
    }
    # Backwards compatible: a bare path is the light .icns.
    if args and not args[0].startswith("--"):
        paths["icns"] = args.pop(0)
    while args:
        flag = args.pop(0)
        if flag == "--icns":
            paths["icns"] = args.pop(0)
        elif flag == "--dark-icns":
            paths["dark_icns"] = args.pop(0)
        elif flag == "--icon-bundle":
            paths["icon_bundle"] = args.pop(0)
        else:
            raise SystemExit(f"unknown option: {flag}")

    tmp = tempfile.mkdtemp(prefix="lumen-icon-")
    try:
        print(f"rendering {BASE_SIZE}px light tile…")
        light_master = os.path.join(tmp, "light.png")
        write_png(light_master, BASE_SIZE, render_tile(BASE_SIZE, dark=False))

        print(f"rendering {BASE_SIZE}px dark tile…")
        dark_master = os.path.join(tmp, "dark.png")
        write_png(dark_master, BASE_SIZE, render_tile(BASE_SIZE, dark=True))

        print(f"rendering {BASE_SIZE}px glyph layer…")
        glyph = os.path.join(tmp, "glyph.png")
        write_png(glyph, BASE_SIZE, render_glyph(BASE_SIZE))

        write_icns(paths["icns"], light_master)
        print(f"wrote {paths['icns']} ({os.path.getsize(paths['icns'])} bytes)")

        write_icns(paths["dark_icns"], dark_master)
        print(f"wrote {paths['dark_icns']} "
              f"({os.path.getsize(paths['dark_icns'])} bytes)")

        write_icon_bundle(paths["icon_bundle"], glyph)
        print(f"wrote {paths['icon_bundle']}/icon.json + Assets/LumenBulb.png")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
