"""Draws the App Store icon, ios/Assets.xcassets/AppIcon.appiconset/AppIcon-1024.png.

The same picture as assets/icon.png, drawn at 1024x1024 rather than enlarged,
on an opaque background (the App Store refuses icons with transparency; iOS
rounds the corners itself). Xcode's actool makes every smaller size from it.

    python3 ios/draw-icon.py      # needs Pillow
"""
from pathlib import Path

from PIL import Image, ImageDraw

BACKGROUND = (27, 27, 27)
BODY, BAR = (29, 43, 58), (44, 65, 87)
RED, YELLOW, GREEN = (255, 107, 107), (255, 209, 102), (92, 214, 168)
CURSOR = (232, 238, 244)


def draw(size):
    """The icon at `size` pixels; coordinates are those of the 512-pixel original."""
    k = size * 4 / 512  # drawn four times larger, then reduced: smooth edges
    big = size * 4
    image = Image.new("RGB", (big, big), BACKGROUND)
    d = ImageDraw.Draw(image)

    def s(*v):
        return [x * k for x in v]

    d.rounded_rectangle(s(16, 16, 496, 496), radius=72 * k, fill=BODY)
    title = Image.new("L", (big, big), 0)
    ImageDraw.Draw(title).rounded_rectangle(s(16, 16, 496, 496), radius=72 * k, fill=255)
    ImageDraw.Draw(title).rectangle(s(0, 121, 512, 512), fill=0)
    image.paste(BAR, mask=title)
    for x, colour in ((80.5, RED), (140.5, YELLOW), (200.5, GREEN)):
        d.ellipse(s(x - 17.5, 50.5, x + 17.5, 85.5), fill=colour)
    d.polygon(s(80, 237, 209, 288.5, 209, 313.5, 80, 366, 80, 339.5, 175, 301.5, 80, 263.5), fill=GREEN)
    d.rectangle(s(240, 416, 390, 439), fill=CURSOR)
    return image.resize((size, size), Image.LANCZOS)


if __name__ == "__main__":
    out = Path(__file__).parent / "Assets.xcassets/AppIcon.appiconset/AppIcon-1024.png"
    draw(1024).save(out, optimize=True)
    print(f"wrote {out}")
