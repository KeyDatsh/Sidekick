"""Draws the Sidekick icon: the Jarvis core of the deck in cyan (a dark disc, an outer ring broken into
five arcs, a thin inner ring and a glowing centre). Writes icon.png (512) and icon.ico (16-256).

    python app/icons/make_icon.py

The same drawing as src/icon.rs, which gives the tray and the taskbar the core in the colour of the
mode at run time; keep the two alike. Below 24 px the arcs become a whole ring, which reads better.
"""

from pathlib import Path

import numpy as np
from PIL import Image

HERE = Path(__file__).parent
# --mode in ui/style.css for work mode.
CYAN = np.array([0x4F, 0xD8, 0xFF]) / 255.0
SAMPLES = 4


def smooth(e0, e1, x):
    t = np.clip((x - e0) / (e1 - e0), 0.0, 1.0)
    return t * t * (3.0 - 2.0 * t)


def core(size, colour=CYAN):
    n = size * SAMPLES
    c = (np.arange(n) + 0.5) / n * 2.0 - 1.0
    x, y = np.meshgrid(c, c)
    d = np.sqrt(x * x + y * y)
    rgb = np.zeros((n, n, 3))
    a = np.zeros((n, n))

    def over(col, alpha):
        nonlocal rgb, a
        alpha = np.clip(alpha, 0.0, 1.0)
        out = alpha + a * (1.0 - alpha)
        col = np.broadcast_to(col, rgb.shape) if np.ndim(col) == 1 else col
        safe = np.where(out > 0, out, 1.0)
        rgb = (col * alpha[..., None] + rgb * (a * (1.0 - alpha))[..., None]) / safe[..., None]
        a = out

    def band(lo, hi):
        return smooth(lo - 0.025, lo, d) * (1.0 - smooth(hi, hi + 0.025, d))

    over(np.array([0.02, 0.05, 0.07]), 0.94 * (1.0 - smooth(0.96, 0.99, d)))
    over(colour, 0.35 * band(0.90, 0.95))
    if size >= 24:
        turn = np.mod(np.arctan2(y, x) / (2 * np.pi) + 1.08, 1.0) * 5.0
        f = np.mod(turn, 1.0)
        arcs = smooth(0.0, 0.04, f) * (1.0 - smooth(0.70, 0.74, f))
    else:
        arcs = 1.0
    over(colour, band(0.70, 0.82) * arcs)
    over(colour, 0.75 * band(0.50, 0.56))
    over(colour, 0.45 * (1.0 - smooth(0.2, 0.48, d)))
    mix = smooth(0.05, 0.32, d)[..., None]
    over(1.0 + (colour - 1.0) * mix, 1.0 - smooth(0.28, 0.36, d))

    # Average each block of samples, premultiplied so the edges do not darken.
    pre = np.concatenate([rgb * a[..., None], a[..., None]], axis=2)
    pre = pre.reshape(size, SAMPLES, size, SAMPLES, 4).mean(axis=(1, 3))
    alpha = pre[..., 3:4]
    out = np.concatenate([np.where(alpha > 0, pre[..., :3] / np.where(alpha > 0, alpha, 1), 0), alpha], axis=2)
    return Image.fromarray(np.round(out * 255).astype(np.uint8), "RGBA")


def main():
    core(512).save(HERE / "icon.png")
    sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
    images = [core(s) for s in sizes]
    images[-1].save(HERE / "icon.ico", sizes=[(s, s) for s in sizes], append_images=images[:-1])
    print("wrote icon.png and icon.ico")


if __name__ == "__main__":
    main()
