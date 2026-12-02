"""Draws the Sidekick icon: a dark tile with a cyan speech bubble (meetings, translation), a check in it
(tasks) and a spark (the assistant). Writes icon.png (512) and icon.ico (16-256).

    python app/icons/make_icon.py

Each size is drawn 8x larger and scaled down; 32 px and below drop the spark and thicken the check,
which would blur away there.
"""

from pathlib import Path

from PIL import Image, ImageDraw

HERE = Path(__file__).parent
SCALE = 8
# The app's accent (--accent in ui/style.css) and dark panel colours.
CYAN_TOP, CYAN_BOTTOM = (127, 220, 255), (56, 176, 240)
TILE_TOP, TILE_BOTTOM = (38, 54, 66), (14, 20, 25)
INK = (12, 36, 48)
SPARK = (236, 251, 255)


def gradient(size, top, bottom):
    im = Image.new("RGBA", (1, size))
    for y in range(size):
        t = y / max(size - 1, 1)
        im.putpixel((0, y), tuple(round(a + (b - a) * t) for a, b in zip(top, bottom)) + (255,))
    return im.resize((size, size))


def masked(size, fill, draw_mask):
    mask = Image.new("L", (size, size), 0)
    draw_mask(ImageDraw.Draw(mask))
    layer = Image.new("RGBA", (size, size), (0, 0, 0, 0))
    layer.paste(fill, (0, 0), mask)
    return layer


def draw(px):
    small = px <= 32
    n = px * SCALE
    u = n / 1024  # design units: a 1024 canvas
    im = Image.new("RGBA", (n, n), (0, 0, 0, 0))

    # Tile, with a faint light edge at the top.
    m = 24 * u if small else 40 * u
    tile = lambda d, inset=0: d.rounded_rectangle((m + inset, m + inset, n - m - inset, n - m - inset), radius=220 * u, fill=255)
    im.alpha_composite(masked(n, Image.new("RGBA", (n, n), (255, 255, 255, 28)), tile))
    im.alpha_composite(masked(n, gradient(n, TILE_TOP, TILE_BOTTOM), lambda d: tile(d, 6 * u)))

    # Speech bubble with its tail at the bottom left; bigger when small.
    if small:
        box, radius, tail = (150, 210, 874, 720), 170, [(250, 680), (430, 720), (210, 880)]
    else:
        box, radius, tail = (190, 250, 834, 700), 150, [(290, 660), (430, 700), (250, 830)]
    box = tuple(v * u for v in box)
    tail = [(x * u, y * u) for x, y in tail]

    def bubble(d):
        d.rounded_rectangle(box, radius=radius * u, fill=255)
        d.polygon(tail, fill=255)

    im.alpha_composite(masked(n, gradient(n, CYAN_TOP, CYAN_BOTTOM), bubble))

    # The check, centred in the bubble.
    cx, cy = (box[0] + box[2]) / 2, (box[1] + box[3]) / 2
    w = (110 if small else 78) * u
    pts = [(cx - 165 * u, cy + 5 * u), (cx - 50 * u, cy + 115 * u), (cx + 170 * u, cy - 115 * u)]
    d = ImageDraw.Draw(im)
    d.line(pts, fill=INK + (255,), width=round(w), joint="curve")
    for x, y in (pts[0], pts[-1]):
        d.ellipse((x - w / 2, y - w / 2, x + w / 2, y + w / 2), fill=INK + (255,))

    # Spark at the top right: a four-pointed star.
    if not small:
        sx, sy, r, k = 772 * u, 262 * u, 104 * u, 0.26
        star = [(sx, sy - r), (sx + r * k, sy - r * k), (sx + r, sy), (sx + r * k, sy + r * k),
                (sx, sy + r), (sx - r * k, sy + r * k), (sx - r, sy), (sx - r * k, sy - r * k)]
        halo = 1.35
        d.polygon([(sx + (x - sx) * halo, sy + (y - sy) * halo) for x, y in star], fill=TILE_BOTTOM + (255,))
        d.polygon(star, fill=SPARK + (255,))

    return im.resize((px, px), Image.LANCZOS)


def main():
    sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
    images = {px: draw(px) for px in sizes}
    draw(512).save(HERE / "icon.png")
    # Pillow writes one frame per size from the largest image unless each is given.
    images[256].save(HERE / "icon.ico", sizes=[(px, px) for px in sizes], append_images=[images[px] for px in sizes[:-1]])
    print("icon.png, icon.ico:", sizes)


if __name__ == "__main__":
    main()
