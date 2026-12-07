"""Build the meter's class icons from the full-size emblems in art/class-icons.

The emblems are fine linework at 1024 px; the meter draws them at 20 px (15 px
in the slim layout), where lines that thin blur away. So each is, at a working
size: cropped to the emblem and squared; its shape thickened, so its strokes
come out at least about a pixel wide; filled with the class's colour, a little
lighter at the top; given a dark rim, which keeps it clear on any bar; and
then scaled to OUT px (three times the meter's size, sharp on high-DPI
screens) and lightly sharpened.

    python tools/class-icons/build_icons.py [--out public/assets] [--grow 6] [--rim 4]

Writes <Korean class name>.png, the names the pages load (meter.js and the
rest use ./assets/<class>.png).
"""

import argparse
import colorsys
import pathlib

from PIL import Image, ImageChops, ImageFilter

ROOT = pathlib.Path(__file__).resolve().parents[2]
SRC = ROOT / "art" / "class-icons"

# English file -> the Korean name the pages use, and the class colour: the
# main colour of the icons these replace (the game's own emblems, sampled from
# their brighter pixels), deeper than the bright class colours of the meter's
# text (core.js jobColorMap).
CLASSES = {
    "gladiator": ("검성", "#57A0B2"),
    "templar": ("수호성", "#7496EE"),
    "ranger": ("궁성", "#449472"),
    "assassin": ("살성", "#72AE69"),
    "sorcerer": ("마도성", "#986BD6"),
    # Brighter than sampled: its lines are the thinnest, and read only light.
    "spiritmaster": ("정령성", "#D266D4"),
    "cleric": ("치유성", "#CFB15E"),
    # A little more orange than sampled.
    "chanter": ("호법성", "#D98432"),
    "fighter": ("권성", "#BD314C"),
}

WORK = 512  # working size: the emblem's square
# Emblems whose lines run close together merge when thickened as much as the
# rest: their own thickening, at the working size.
GROW = {"spiritmaster": 1, "sorcerer": 2}
OUT = 64


def rgb(hex_colour):
    h = hex_colour.lstrip("#")
    return tuple(int(h[i:i + 2], 16) for i in (0, 2, 4))


def vivid(c, sat=1.3, val=1.1):
    """A sampled colour made livelier: the emblem's shading darkens it again."""
    h, s, v = colorsys.rgb_to_hsv(*(x / 255 for x in c))
    return tuple(round(x * 255) for x in colorsys.hsv_to_rgb(h, min(1, s * sat), min(1, v * val)))


def mix(a, b, t):
    return tuple(round(x + (y - x) * t) for x, y in zip(a, b))


def grow(mask, px):
    """Thicken a mask by px on every side (odd max-filter sizes, in steps)."""
    while px > 0:
        step = min(px, 6)
        mask = mask.filter(ImageFilter.MaxFilter(step * 2 + 1))
        px -= step
    return mask


def place(channel, box, margin):
    """`channel` cropped to `box`, squared and set in the working size."""
    part = channel.crop(box)
    w, h = part.size
    side = max(w, h)
    square = Image.new("L", (side, side), 0)
    square.paste(part, ((side - w) // 2, (side - h) // 2))
    shape = square.resize((WORK - 2 * margin, WORK - 2 * margin), Image.LANCZOS)
    out = Image.new("L", (WORK, WORK), 0)
    out.paste(shape, (margin, margin))
    return out


def build(src, colour, grow_px, rim_px, out_px=OUT):
    im = Image.open(src).convert("RGBA")
    alpha = im.getchannel("A").point(lambda a: 255 if a > 96 else 0)
    box = alpha.getbbox()
    # A margin for the rim and the thickening, then the working size.
    margin = round(WORK * 0.03)
    mask = place(alpha, box, margin)
    # The emblem's own light and dark (the templar's shield is one solid
    # shape, its detail drawn in darker grey): its lightness, stretched to
    # the icon's own range, shades the fill, so the detail survives.
    lum = place(im.convert("L"), box, margin)
    inside = [v for v, a in zip(lum.getdata(), mask.getdata()) if a > 200]
    inside.sort()
    lo, hi = (inside[len(inside) // 20], inside[-len(inside) // 20 - 1]) if inside else (0, 255)
    span = max(1, hi - lo)
    # Never below 62%: darker, thin lines sank toward the rim.
    shade = lum.point(lambda v: round(255 * (0.62 + 0.38 * min(1, max(0, (v - lo) / span)))))
    shade = grow(shade, grow_px)
    mask = mask.point(lambda a: 255 if a > 110 else 0)
    body = grow(mask, grow_px)
    rim = grow(body, rim_px)

    # The fill: the class colour, lighter at the top, a touch deeper below.
    base = vivid(rgb(colour))
    top, bottom = mix(base, (255, 255, 255), 0.35), mix(base, (0, 0, 0), 0.12)
    fill = Image.new("RGBA", (WORK, WORK))
    px = fill.load()
    for y in range(WORK):
        c = mix(top, bottom, y / (WORK - 1))
        for x in range(WORK):
            px[x, y] = (*c, 255)

    # Shaded by the emblem's own tones (flat where it is all one tone).
    fill = ImageChops.multiply(fill, Image.merge("RGBA", (shade, shade, shade, Image.new("L", (WORK, WORK), 255))))
    out = Image.new("RGBA", (WORK, WORK), (0, 0, 0, 0))
    dark = Image.new("RGBA", (WORK, WORK), (4, 5, 9, 255))
    out.paste(dark, (0, 0), rim)
    out.paste(fill, (0, 0), body)
    small = out.resize((out_px, out_px), Image.LANCZOS)
    # Sharpen the colour, not the edge's fade.
    a = small.getchannel("A")
    sharp = small.convert("RGB").filter(ImageFilter.UnsharpMask(radius=1, percent=60, threshold=2))
    sharp.putalpha(a)
    return sharp


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=str(ROOT / "public" / "assets"))
    ap.add_argument("--grow", type=int, default=3, help="thickening at the working size, px")
    ap.add_argument("--rim", type=int, default=6, help="dark rim at the working size, px")
    ap.add_argument("--english", action="store_true", help="name files in English (previews)")
    ap.add_argument("--plugins", action="store_true",
                    help="as the plugins name them (English, the Spiritmaster 'elementalist')")
    ap.add_argument("--size", type=int, default=OUT, help="output size, px")
    args = ap.parse_args()
    out = pathlib.Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    for english, (korean, colour) in CLASSES.items():
        icon = build(SRC / f"{english}.png", colour, GROW.get(english, args.grow), args.rim, args.size)
        if args.plugins:
            name = "elementalist" if english == "spiritmaster" else english
        else:
            name = english if args.english else korean
        icon.save(out / f"{name}.png", optimize=True)
    print(f"{len(CLASSES)} icons -> {out}")


if __name__ == "__main__":
    main()
