#!/usr/bin/env python3
"""Render the Danmo Router app icon and every size the desktop bundle needs.

The visual language is borrowed from Danmo Novel / DanQing Studio so the apps
read as one family: a full-bleed deep-ink ground and the three traditional
pigments (朱砂 vermilion, 石青 azurite, 赭石 ochre). Danmo Router is a gateway,
so the mark is a cream routing plate whose cinnabar inlet fans out to three
azurite outlets.

Everything is drawn at 4x and downsampled once, so edges are anti-aliased
without a vector toolkit. Run from the repository root:

    python3 scripts/make_app_icon.py

Outputs:
    apps/desktop/src-tauri/icons/*  (PNG set, .icns, .ico)
    apps/admin/public/favicon.png
    apps/user/public/favicon.png
    apps/desktop/ui/favicon.png
"""

from __future__ import annotations

import shutil
import subprocess
import tempfile
from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent

# Pigments shared with Danmo Novel, sampled from its shipped icon.
INK = (58, 22, 32)  # #3A1620  deep plum ink ground
VERMILION = (201, 55, 86)  # #C93756  朱砂 — the inlet
AZURITE = (42, 122, 130)  # #2A7A82  石青 — the routed traces
OCHRE = (200, 172, 128)  # #C8AC80  赭石 — plate edge warmth

# Paper is warmed ochre, not pure white: on a plum ground a cream plate reads as
# a physical object, while white reads as a hole punched in the icon.
PAPER = (242, 230, 208)  # #F2E6D0
PAPER_SHADE = (223, 203, 172)

SS = 4  # supersample factor
S = 1024  # master size


def lerp(a, b, t):
    return tuple(round(a[i] + (b[i] - a[i]) * t) for i in range(3))


def ground(size: int) -> Image.Image:
    """Full-bleed ink ground with a soft top-left lift.

    A flat fill looks dead at 1024pt and muddy at 20pt; a very low-contrast
    diagonal wash keeps depth without reading as a gradient.
    """
    img = Image.new("RGB", (size, size), INK)
    px = img.load()
    light = lerp(INK, (76, 34, 48), 1.0)
    for y in range(size):
        for x in range(size):
            d = (x + y) / (2 * size)
            t = max(0.0, 1.0 - d * 1.55) ** 2
            px[x, y] = lerp(INK, light, t * 0.55)
    return img


def stroke(draw: ImageDraw.ImageDraw, points, width: float, fill) -> None:
    """Polyline with round caps and joins, in already-supersampled pixels."""
    draw.line(points, fill=fill, width=round(width), joint="curve")
    r = width / 2
    for x, y in points:
        draw.ellipse([x - r, y - r, x + r, y + r], fill=fill)


def bezier(p0, p1, p2, p3, n: int = 28) -> list[tuple[float, float]]:
    pts = []
    for i in range(n + 1):
        t = i / n
        u = 1 - t
        x = u**3 * p0[0] + 3 * u**2 * t * p1[0] + 3 * u * t**2 * p2[0] + t**3 * p3[0]
        y = u**3 * p0[1] + 3 * u**2 * t * p1[1] + 3 * u * t**2 * p2[1] + t**3 * p3[1]
        pts.append((x, y))
    return pts


def draw_master(size: int = S) -> Image.Image:
    big = size * SS
    img = ground(big).convert("RGB")
    d = ImageDraw.Draw(img)

    def p(v: float) -> float:
        return v * SS

    # Cream routing plate, same ~59% span as Danmo Novel's book so the pair
    # sits at the same visual weight. One ochre lip is enough to show thickness.
    left, top, right, bottom = 214.0, 304.0, 810.0, 712.0
    radius = 46.0
    d.rounded_rectangle(
        [p(left), p(top + 18), p(right), p(bottom + 18)],
        radius=p(radius),
        fill=OCHRE,
    )
    d.rounded_rectangle(
        [p(left), p(top), p(right), p(bottom)],
        radius=p(radius),
        fill=PAPER,
    )

    # Inlet: the only vermilion mass, naming 丹 and marking where traffic enters.
    inlet = (338.0, 508.0)
    inlet_r = 40.0
    join = (478.0, 508.0)
    outlets = [(700.0, 392.0), (700.0, 508.0), (700.0, 624.0)]
    trace_w = p(30.0)

    stroke(d, [(p(inlet[0]), p(inlet[1])), (p(join[0]), p(join[1]))], trace_w, AZURITE)
    stroke(
        d,
        [(p(x), p(y)) for x, y in bezier(join, (560.0, 508.0), (608.0, 392.0), outlets[0])],
        trace_w,
        AZURITE,
    )
    stroke(d, [(p(join[0]), p(join[1])), (p(outlets[1][0]), p(outlets[1][1]))], trace_w, AZURITE)
    stroke(
        d,
        [(p(x), p(y)) for x, y in bezier(join, (560.0, 508.0), (608.0, 624.0), outlets[2])],
        trace_w,
        AZURITE,
    )

    join_r = 16.0
    d.ellipse(
        [p(join[0] - join_r), p(join[1] - join_r), p(join[0] + join_r), p(join[1] + join_r)],
        fill=AZURITE,
    )
    outlet_r = 28.0
    for ox, oy in outlets:
        d.ellipse(
            [p(ox - outlet_r), p(oy - outlet_r), p(ox + outlet_r), p(oy + outlet_r)],
            fill=AZURITE,
        )

    # Redraw the inlet on top so the trunk does not eat the cinnabar disc.
    d.ellipse(
        [p(inlet[0] - inlet_r), p(inlet[1] - inlet_r), p(inlet[0] + inlet_r), p(inlet[1] + inlet_r)],
        fill=VERMILION,
    )

    return img.resize((size, size), Image.LANCZOS)


def write_desktop(master: Image.Image) -> None:
    icons = ROOT / "apps/desktop/src-tauri/icons"
    icons.mkdir(parents=True, exist_ok=True)
    master = master.convert("RGBA")
    for name, px in [
        ("32x32.png", 32),
        ("64x64.png", 64),
        ("128x128.png", 128),
        ("128x128@2x.png", 256),
        ("icon.png", 512),
    ]:
        master.resize((px, px), Image.LANCZOS).save(icons / name)

    master.save(
        icons / "icon.ico",
        sizes=[(16, 16), (32, 32), (48, 48), (64, 64), (128, 128), (256, 256)],
    )

    if shutil.which("iconutil"):
        with tempfile.TemporaryDirectory() as td:
            iconset = Path(td) / "icon.iconset"
            iconset.mkdir()
            for base in (16, 32, 128, 256, 512):
                for scale in (1, 2):
                    px = base * scale
                    suffix = "" if scale == 1 else "@2x"
                    master.resize((px, px), Image.LANCZOS).save(
                        iconset / f"icon_{base}x{base}{suffix}.png"
                    )
            subprocess.run(
                ["iconutil", "-c", "icns", str(iconset), "-o", str(icons / "icon.icns")],
                check=False,
                capture_output=True,
            )


def write_favicons(master: Image.Image) -> None:
    favicon = master.convert("RGBA").resize((64, 64), Image.LANCZOS)
    for rel in (
        "apps/admin/public/favicon.png",
        "apps/user/public/favicon.png",
        "apps/desktop/ui/favicon.png",
    ):
        path = ROOT / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        favicon.save(path)


def write_preview(master: Image.Image) -> None:
    """Contact sheet so the mark can be judged at real sizes."""
    sizes = [256, 180, 120, 80, 40, 20]
    pad = 24
    width = sum(sizes) + pad * (len(sizes) + 1)
    height = 256 + pad * 2
    sheet = Image.new("RGB", (width, height), (244, 244, 246))
    x = pad
    rgba = master.convert("RGBA")
    for s in sizes:
        sheet.paste(rgba.resize((s, s), Image.LANCZOS), (x, pad + (256 - s) // 2))
        x += s + pad
    out = Path("/tmp/danmo-router-app-icon-preview.png")
    sheet.save(out)
    master.save("/tmp/danmo-router-app-icon-master.png")
    print(f"preview: {out}")


def main() -> None:
    master = draw_master()
    write_desktop(master)
    write_favicons(master)
    write_preview(master)
    print("wrote app icon set")


if __name__ == "__main__":
    main()
