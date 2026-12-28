"""Draws the Folio icon: a folded strip of paper that forms an F.

The middle arm is a highlighter stroke. There is no background tile.
"""
from pathlib import Path
from PIL import Image, ImageDraw

N = 2048
u = N / 256
LIGHT, MID, INK = (72, 214, 164, 255), (18, 156, 116, 255), (255, 196, 46, 255)

im = Image.new("RGBA", (N, N), (0, 0, 0, 0))
d = ImageDraw.Draw(im)


def shape(points, color):
    d.polygon([(x * u, y * u) for x, y in points], fill=color)


W = 60  # width of the strip
L, T, R, B = 40, 20, 222, 238
# Stem, cut at an angle where the strip ends.
shape([(L, T + W), (L + W, T + W), (L + W, B - W * 0.55), (L, B)], MID)
# Top arm: the strip folds over at 45 degrees, so the corner is a crease and not a square.
shape([(L, T + W), (L + W, T), (R, T), (R - W * 0.55, T + W)], LIGHT)
# Highlighter stroke, set apart from the stem.
shape([(L + W + 14, 106), (194, 106), (194 - 48 * 0.55, 154), (L + W + 14, 154)], INK)

here = Path(__file__).parent
im.resize((256, 256), Image.LANCZOS).save(here / "folio.png")
sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
imgs = [im.resize((s, s), Image.LANCZOS) for s in sizes]
imgs[-1].save(here / "folio.ico", sizes=[(s, s) for s in sizes], append_images=imgs[:-1])
(here / "folio.rgba").write_bytes(im.resize((64, 64), Image.LANCZOS).tobytes())
