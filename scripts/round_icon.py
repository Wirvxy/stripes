"""Rounds the corners of the Windows icon. The iPhone rounds its own, so that picture stays square.

  python scripts/round_icon.py SQUARE.ico assets/icon/icon.ico

Every size keeps its own picture; only the corners become transparent.
"""
import sys

from PIL import Image

# Half a side is 1. A higher power is boxier; 5 is close to the shape of iPhone icons.
POWER = 5
FINE = 8


def mask(side):
    n = side * FINE
    half = n / 2
    big = Image.new("L", (n, n))
    big.putdata([255 if abs((x + .5) / half - 1) ** POWER + abs((y + .5) / half - 1) ** POWER <= 1 else 0
                 for y in range(n) for x in range(n)])
    return big.resize((side, side), Image.BOX)


source = Image.open(sys.argv[1])
pictures = []
for size in sorted(source.info["sizes"]):
    p = source.ico.getimage(size).convert("RGBA")
    p.putalpha(mask(size[0]))
    pictures.append(p)
pictures[-1].save(sys.argv[2], sizes=[p.size for p in pictures], append_images=pictures[:-1])
