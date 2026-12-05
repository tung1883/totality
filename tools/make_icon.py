"""Draw the Totality app icon (three bodies in one line, same design as app/ui/logo.svg) into
app/src-tauri/icons/icon.ico. Small sizes get a larger third body so it stays visible.
Run:  python tools/make_icon.py"""
from pathlib import Path
from PIL import Image, ImageDraw

OUT = Path(__file__).resolve().parent.parent / 'app' / 'src-tauri' / 'icons' / 'icon.ico'
INK, PAPER, SAND = (16, 16, 18, 255), (241, 238, 232, 255), (217, 184, 140, 255)
K = 8                                      # drawn eight times as large as the 256 grid, then scaled down


def icon(size):
    img = Image.new('RGBA', (256 * K, 256 * K), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    d.rounded_rectangle([8 * K, 8 * K, 248 * K, 248 * K], radius=54 * K, fill=INK)
    third = (205, 51, 17) if size <= 32 else (207, 49, 12)
    for (x, y, r), colour in (((99, 157, 55), PAPER), ((169, 87, 30), SAND), (third, PAPER)):
        d.ellipse([(x - r) * K, (y - r) * K, (x + r) * K, (y + r) * K], fill=colour)
    return img.resize((size, size), Image.LANCZOS)


if __name__ == '__main__':
    sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
    imgs = [icon(n) for n in sizes]
    imgs[-1].save(OUT, format='ICO', sizes=[(n, n) for n in sizes], append_images=imgs[:-1])
    print('wrote', OUT)
