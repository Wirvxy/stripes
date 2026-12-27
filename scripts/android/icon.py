"""Makes the Android icon and the painting for the app's screens from assets/icon.

  python android_icon.py REPO [PREVIEW.png]

The launcher shows a circle or a rounded square of 72 of the 108 units and may move the picture a little,
so the paper goes on to the edge. The whole tiger lies in the circle of 66 units that is always visible.
"""
import sys
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFilter

repo = Path(sys.argv[1])
res = repo / "android/app/src/main/res"
square = Image.open(repo / "assets/icon/icon-1024.png").convert("RGB")
DENSITIES = {"mdpi": 1, "hdpi": 1.5, "xhdpi": 2, "xxhdpi": 3, "xxxhdpi": 4}
SAFE, CANVAS = 66, 108

a = np.asarray(square).astype(np.float32)
r, g, b = a[..., 0], a[..., 1], a[..., 2]
light = a.mean(-1)
# The paper is light and nearly grey. Everything else is the tiger.
tiger = ((r - b > 60) | (light < 150))
tiger = np.asarray(Image.fromarray((tiger * 255).astype(np.uint8)).filter(ImageFilter.MedianFilter(7))) > 127
ys, xs = np.nonzero(tiger)

# Smallest circle around the tiger.
pts = np.stack([xs, ys], 1).astype(np.float64)
c = pts.mean(0)
step = 100.0
while step > .05:
    best = np.hypot(*(pts - c).T).max()
    for d in ((1, 0), (-1, 0), (0, 1), (0, -1)):
        n = c + np.array(d) * step
        if np.hypot(*(pts - n).T).max() < best:
            c = n
            break
    else:
        step /= 2
radius = np.hypot(*(pts - c).T).max()
print("tiger", xs.min(), ys.min(), xs.max(), ys.max(), "circle", c.round(), radius.round())


def blur(x, s):
    p = int(3 * s)
    y = np.pad(x.astype(np.float32), p, mode="symmetric")
    f = [np.exp(-2 * (np.pi * s * np.fft.fftfreq(n)) ** 2) for n in y.shape]
    return np.fft.ifft2(np.fft.fft2(y) * f[0][:, None] * f[1][None]).real[p:-p, p:-p].astype(np.float32)


# Paper without the tiger: what lies around it spread over its place.
wide = np.asarray(Image.fromarray((tiger * 255).astype(np.uint8)).filter(ImageFilter.MaxFilter(25))) > 0
keep = (~wide).astype(np.float32)
paper = a.copy()
todo = wide.copy()
for s in (20, 60, 200):
    w = blur(keep, s)
    now = todo & (w > .05)
    for i in range(3):
        paper[..., i][now] = (blur(a[..., i] * keep, s) / np.maximum(w, 1e-4))[now]
    todo &= ~now

side = int(round(2 * radius * CANVAS / SAFE))
x0, y0 = (int(round(v - side / 2)) for v in c)
pad = max(0, -x0, -y0, x0 + side - 1024, y0 + side - 1024) + 2
big = np.pad(paper, ((pad, pad), (pad, pad), (0, 0)), mode="reflect")
big[pad:pad + 1024, pad:pad + 1024] = a
colour = Image.fromarray(big.clip(0, 255).astype(np.uint8)).crop((x0 + pad, y0 + pad, x0 + pad + side, y0 + pad + side))

# One colour, for themed icons: the brush strokes only.
ink = np.clip((135 - (0.6 * r + 0.3 * g + 0.1 * b)) / 50, 0, 1) * (blur(tiger.astype(np.float32), 3) > .2)
inkbig = np.pad(ink, pad)
stroke = Image.fromarray((inkbig * 255).astype(np.uint8)).crop((x0 + pad, y0 + pad, x0 + pad + side, y0 + pad + side))

for name, k in DENSITIES.items():
    n = round(CANVAS * k)
    folder = res / f"mipmap-{name}"
    folder.mkdir(parents=True, exist_ok=True)
    small = colour.resize((n, n), Image.LANCZOS).filter(ImageFilter.UnsharpMask(.6, 60, 0))
    small.save(folder / "icon_front.webp", quality=92, method=6)
    # Thin strokes would fade at this size: thicken a little, then sharpen the edge.
    m = stroke.filter(ImageFilter.GaussianBlur(2)).resize((n, n), Image.LANCZOS)
    m = m.point(lambda v: max(0, min(255, int((v - 70) * 255 / 110))))
    out = Image.new("RGBA", (n, n), (255, 255, 255, 0))
    out.putalpha(m)
    out.save(folder / "icon_mono.webp", lossless=True, method=6)

(res / "drawable-nodpi").mkdir(parents=True, exist_ok=True)
square.save(res / "drawable-nodpi/tiger.webp", quality=88, method=6)

if len(sys.argv) > 2:
    sheet = Image.new("RGB", (1500, 900), (90, 110, 130))
    x = 20
    for name, k in reversed(DENSITIES.items()):
        n = round(CANVAS * k)
        cut = round(18 * k)
        for row, f in enumerate(("icon_front", "icon_mono")):
            i = Image.open(res / f"mipmap-{name}/{f}.webp").convert("RGBA")
            if row:
                bg = Image.new("RGBA", i.size, (208, 188, 255, 255))
                dark = Image.new("RGBA", i.size, (56, 30, 114, 255))
                bg.paste(dark, (0, 0), i.getchannel("A"))
                i = bg
            v = n - 2 * cut
            m = Image.new("L", (v * 4, v * 4))
            ImageDraw.Draw(m).ellipse((0, 0, v * 4, v * 4), fill=255)
            i = i.crop((cut, cut, cut + v, cut + v))
            sheet.paste(i, (x, 20 + row * 320), m.resize((v, v), Image.LANCZOS))
        x += v + 20
    f = colour.resize((432, 432), Image.LANCZOS)
    ImageDraw.Draw(f).ellipse((84, 84, 348, 348), outline=(0, 120, 255))
    sheet.paste(f, (1040, 20))
    # as large as on a real phone, three times
    for row, f in enumerate(("icon_front", "icon_mono")):
        i = Image.open(res / f"mipmap-xhdpi/{f}.webp").convert("RGBA").crop((36, 36, 180, 180)).resize((432, 432), Image.NEAREST)
        bg = Image.new("RGBA", i.size, (208, 188, 255, 255) if row else (0, 0, 0, 0))
        if row:
            bg.paste(Image.new("RGBA", i.size, (56, 30, 114, 255)), (0, 0), i.getchannel("A"))
            i = bg
        sheet.paste(i.convert("RGB").resize((330, 330)), (1040 if not row else 700, 500))
    sheet.save(sys.argv[2])
