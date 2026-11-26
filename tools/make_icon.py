"""Draw the Totality app icon (the "diamond ring" eclipse, same design as app/ui/logo.svg) into
app/src-tauri/icons/icon.ico. Small sizes (<= 32 px, used by the tray and title bars) get a heavier ring and a
bigger bead so they stay readable.  Run:  python tools/make_icon.py"""
from pathlib import Path
from PIL import Image, ImageDraw, ImageFilter

S = 1024                      # drawing size; every size is drawn here and scaled down
C = S / 2
K = S / 256                   # svg units -> pixels
OUT = Path(__file__).resolve().parent.parent / 'app' / 'src-tauri' / 'icons' / 'icon.ico'


import functools
@functools.cache
def tile():
    grad = Image.new('RGBA', (S, S))
    px = grad.load()
    a, b = (0x16, 0x16, 0x1a), (0x03, 0x03, 0x04)
    for y in range(S):
        for x in range(0, S):
            t = (x + y) / (2 * S - 2)
            px[x, y] = tuple(round(a[i] + (b[i] - a[i]) * t) for i in range(3)) + (255,)
    mask = Image.new('L', (S, S), 0)
    ImageDraw.Draw(mask).rounded_rectangle([8 * K, 8 * K, 248 * K, 248 * K], radius=56 * K, fill=255)
    out = Image.new('RGBA', (S, S), (0, 0, 0, 0))
    out.paste(grad, (0, 0), mask)
    ImageDraw.Draw(out).rounded_rectangle([8 * K, 8 * K, 248 * K, 248 * K], radius=56 * K, outline=(255, 255, 255, 34), width=round(2 * K))
    return out


@functools.cache
def mark(heavy):
    s = 1.2 * K                               # the mark is drawn at 120 % of its 256 grid, as in logo.svg
    r = 66 * s
    ring = (6 if not heavy else 14) * s
    img = Image.new('RGBA', (S, S), (0, 0, 0, 0))

    glow = Image.new('RGBA', (S, S), (0, 0, 0, 0))
    gd = ImageDraw.Draw(glow)
    gd.ellipse([C - r - 10 * s, C - r - 10 * s, C + r + 10 * s, C + r + 10 * s], outline=(255, 226, 189, 150), width=round(22 * s))
    img = Image.alpha_composite(img, glow.filter(ImageFilter.GaussianBlur(14 * s)))

    d = ImageDraw.Draw(img)
    d.ellipse([C - r - ring / 2, C - r - ring / 2, C + r + ring / 2, C + r + ring / 2], fill=(255, 240, 218, 235))
    d.ellipse([C - r + ring / 2, C - r + ring / 2, C + r - ring / 2, C + r - ring / 2], fill=(0, 0, 0, 255))

    bx, by = C + 46.67 * s, C - 46.67 * s
    halo = Image.new('RGBA', (S, S), (0, 0, 0, 0))
    hr = 30 * s
    ImageDraw.Draw(halo).ellipse([bx - hr, by - hr, bx + hr, by + hr], fill=(255, 236, 210, 200))
    img = Image.alpha_composite(img, halo.filter(ImageFilter.GaussianBlur(12 * s)))
    d = ImageDraw.Draw(img)
    br = (11 if not heavy else 19) * s
    d.ellipse([bx - br, by - br, bx + br, by + br], fill=(255, 255, 255, 255))
    arm, waist = (30 if not heavy else 24) * s, (3.5 if not heavy else 5) * s
    d.polygon([(bx, by - arm), (bx + waist, by - waist), (bx + arm, by), (bx + waist, by + waist),
               (bx, by + arm), (bx - waist, by + waist), (bx - arm, by), (bx - waist, by - waist)], fill=(255, 255, 255, 245))
    return img


def icon(size):
    t = tile()
    m = mark(heavy=size <= 32)
    m.putalpha(Image.composite(m.getchannel('A'), Image.new('L', m.size, 0), t.getchannel('A')))  # the glow stays inside the tile
    big = Image.alpha_composite(t, m)
    return big.resize((size, size), Image.LANCZOS)


if __name__ == '__main__':
    sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256]
    imgs = [icon(n) for n in sizes]
    imgs[-1].save(OUT, format='ICO', sizes=[(n, n) for n in sizes], append_images=imgs[:-1])
    print('wrote', OUT)
