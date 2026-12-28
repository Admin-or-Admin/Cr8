#!/usr/bin/env python3
"""Draws every picture of the logo from the shapes below. Needs Pillow. Run it after a change: python3 logo/make.py
The window draws the same shapes itself: see `logo` in window/look.h."""
from pathlib import Path
from PIL import Image, ImageDraw

BLUE, WHITE = (0, 98, 248), (255, 255, 255)
OUTSIDE = [(280, 0), (560, 159), (560, 430), (525, 479), (560, 499), (560, 772), (280, 931), (0, 772), (0, 499), (54, 467), (0, 436), (0, 159)]
TOP = [[(259 - 42.8 * i, 46 + 24.6 * i), (280 - 42.6 * i, 35 + 24.1 * i), (515 - 42.4 * i, 168 + 24.1 * i), (494 - 42.8 * i, 180 + 24.2 * i)] for i in range(6)]
SIDE = [[(30, y), (265, y + 132), (265, y + 159), (30, y + 27)] for y in [196 + 49 * i for i in range(5)] + [534 + 49 * i for i in range(5)]]
EIGHT = [(295, 329), (530, 196), (530, 421), (463, 511), (530, 519), (530, 755), (295, 888), (295, 658), (362, 568), (295, 560)]
HOLES = [[(352, 362), (473, 293), (473, 417), (409, 504), (352, 497)], [(417, 575), (473, 582), (473, 721), (352, 790), (352, 663)]]
SHAPES = [(OUTSIDE, BLUE)] + [(s, WHITE) for s in TOP + SIDE] + [(EIGHT, WHITE)] + [(h, BLUE) for h in HOLES]


def mark(size, height, tile):
    """The logo in the middle of a square. With a tile it stands on a white one with round corners, as macOS wants."""
    n = 4 * size
    img = Image.new("RGBA", (n, n))
    d = ImageDraw.Draw(img)
    if tile:
        d.rounded_rectangle([n * 0.098, n * 0.098, n * 0.902, n * 0.902], n * 0.18, WHITE)
    k = n * height / 931
    for points, color in SHAPES:
        d.polygon([(n / 2 + (x - 280) * k, n / 2 + (y - 465.5) * k) for x, y in points], color)
    return img.resize((size, size), Image.LANCZOS)


if __name__ == "__main__":
    here = Path(__file__).parent
    path = lambda points: "M" + "L".join(f"{x:g} {y:g}" for x, y in points) + "Z"
    paths = "".join(f'<path fill="#{r:02x}{g:02x}{b:02x}" d="{path(p)}"/>' for p, (r, g, b) in SHAPES)
    (here / "cr8.svg").write_text(f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 560 931">{paths}</svg>\n')
    sizes = [16, 32, 48, 64, 128, 256]
    mark(256, 1, False).save(here / "cr8.png")
    mark(256, 1, False).save(here / "cr8.ico", append_images=[mark(s, 1, False) for s in sizes[:-1]], sizes=[(s, s) for s in sizes])
    mark(1024, 0.62, True).save(here / "cr8.icns", append_images=[mark(s, 0.62, True) for s in [32, 64, 128, 256, 512]])
