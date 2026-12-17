#!/usr/bin/env python3
"""The header of BadTerm's own screens: the BADTERM wordmark on one line in
its aura, alive. Baked as a loop the app plays (crates/badterm/src/ui/metal.rs).

    python3 -I site-next/tools/header.py crates/badterm/assets/logo/header.bin
    python3 -I site-next/tools/header.py --look OUT.png     # some of its frames, to look at

The letters, the metal and the ki are the logo's (letterpen.py, powerup.py).
Here the word is shorter and narrower, with hairlines held to a quad and a
quarter (thinner, a B reads as a D), and stands on the top edge of the window under
it. The right end is left black for the version and what the screen is of.

What moves is the crown: each tongue has a whole number of beats in the loop,
so the last frame runs into the first. The streaks in the metal stay where
they are, and once a loop a light passes over it, each cell it crosses a
step up its own ramp.

The file: "BTH1", columns, rows, frames, frames a second (a byte each), then
for each frame its cells, row by row: the CP437 character and the VGA
attribute (background in the high four bits, with iCE colors).
"""

import math
import os
import random
import sys

import numpy as np

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import letterpen  # noqa: E402
import powerup as P  # noqa: E402
from ansi import BLUE, BROWN, CYAN, LBLUE, LCYAN, LGREEN, WHITE, YELLOW, Screen  # noqa: E402

ROWS, FRAMES, FPS = 9, 48, 12
LEFT, CAP = 3, 8                  # the word's first column, and its cap line in quads
SX, SY, GAP = 0.80, 0.56, 0.25    # against the logo's letters
EDGE = 69                         # the fire stops here; the words at the right start after it
SEED = 11
TAU = 2 * math.pi


def word():
    L, x, cells = letterpen.letters(), 0.0, set()
    for ch in "BADTERM":
        w, strokes = L[ch]
        moved = [[(px * SX + x, py * SY, max(pw * (SX + SY) / 2, 1.25 if pw > 1.2 else 0.5)) for px, py, pw in s] for s in strokes]
        cells |= letterpen.raster(moved, int(x + w * SX + 8), h=int(18 * SY) + 3)
        x += w * SX + GAP
    first = min(x for x, _ in cells)
    return {(x - first + LEFT, CAP + y): 0 for x, y in cells if 0 <= CAP + y < ROWS * 2}


def tongues():
    """The crown's beat: where each tongue stands, how tall and wide it is,
    and how often and how far it moves."""
    rng, out, x, k = random.Random(SEED), [], 1.0, 0
    while x < EDGE:
        tall = k % 2 == 0
        out.append((x, rng.uniform(4.4, 6.6) if tall else rng.uniform(1.2, 2.6), rng.uniform(2.1, 2.7) if tall else rng.uniform(1.5, 2.0),
                    rng.choice((1, 2, 2, 3)), rng.random(), rng.uniform(0.4, 1.0)))
        x += rng.uniform(4.2, 5.8)
        k += 1
    return out


def crown(t, beat):
    xs, up = np.arange(80), np.zeros(80)
    for cx, height, half, n, phase, sway in beat:
        a = TAU * (n * t + phase)
        h = height * (0.74 + 0.26 * math.sin(a))
        up = np.maximum(up, h * np.clip(1 - np.abs(xs - cx - sway * math.sin(a + 1.1)) / half, 0, 1) ** 1.4)
    return up


def metal(cv, mask, gleam):
    """powerup.shade_letters' stroke, its nine rows squeezed into this word's
    five. `gleam` is where the passing light is, in columns."""
    G, C, B, N = LGREEN, CYAN, LBLUE, BLUE
    ramp = [(P.DARK, G, C), (P.MEDIUM, G, C), (P.LIGHT, G, C), (P.FULL, C, C), (P.LIGHT, B, C), (P.MEDIUM, B, C), (P.DARK, B, C),
            (P.FULL, B, B), (P.DARK, B, N), (P.MEDIUM, B, N)]
    cells = {}
    for x, qy in mask:
        cells.setdefault((qy // 2, x), [False, False])[qy % 2] = True
    for (y, x), (top, low) in cells.items():
        r = max(0, min(8, int((y * 2 - CAP) / (18 * SY) * 9)))
        a0 = x
        while cells.get((y, a0 - 1)) == [True, True]:
            a0 -= 1
        a1 = x
        while cells.get((y, a1 + 1)) == [True, True]:
            a1 += 1
        n, i = a1 - a0 + 1, x - a0
        lit, flank, streak = i < max(1, (n + 1) // 2), i == n - 1 and n > 1, (x * 5) % 4 if n >= 2 else 3
        if not (top and low):
            c = (G if r == 0 and (x - 1, y * 2 + low) not in mask else C) if r <= 4 else B
            cv.set(x, y * 2, c if top else None)
            cv.set(x, y * 2 + 1, c if low else None)
            continue
        if r == 0 or (x, y * 2 - 1) not in mask:
            k = (1 if streak else 0) if lit and streak in (0, 2) else 3
        elif r <= 2:
            k = (1 if streak else 0) if lit and streak != 3 else 2 if streak == 1 else 4 if not lit and streak == 2 else 3
        elif r <= 4:
            k = (4 if r == 3 else 5) if streak in (0, 2) else 4 if streak == 1 else 3
        elif r <= 6:
            k = 9 if flank else 6 if streak != 1 else 7
        else:
            k = 8 if flank else 6 if streak == 0 else 7
        near = abs(x - y * 0.8 - gleam)
        if near < 2.6:
            k = max(0, k - (3 if near < 1.2 else 2))
        ch, fg, bg = ramp[k]
        if fg == bg:
            cv.set(x, y * 2, fg)
            cv.set(x, y * 2 + 1, fg)
        else:
            cv.glyph(x, y, ch, fg, bg)


def frame(t, mask, beat):
    cv, rng = P.Canvas(), random.Random(SEED)

    def keep(x, qy):
        inside = any((x - k, qy) in mask for k in range(1, 5)) and any((x + k, qy) in mask for k in range(1, 5))
        return inside or x >= EDGE
    d, heat = P.ki(cv, mask, rng, keep, side=2.4, down=1.2, base=1.7, min_blob=18, crown=crown(t, beat))
    # sparks off the tongues: up, drifting, gold to brown
    r = random.Random(SEED + 5)
    for _ in range(9):
        x0, n, phase, drift = r.uniform(6, EDGE), r.choice((1, 1, 2)), r.random(), r.uniform(-1.5, 3)
        v = (n * t + phase) % 1.0
        x, qy = int(x0 + drift * v), int(round(5 - 7 * v))
        if 0 <= x < 79 and qy >= 0 and (x, qy) not in heat and not any((x + a, qy + b) in mask for a in (-1, 0, 1) for b in (-1, 0, 1)) \
                and not cv.fixed.get((x, qy // 2)):
            cv.set(x, qy, WHITE if v < 0.3 else YELLOW if v < 0.7 else BROWN)
    reached = P.outside(mask)
    for qy in range(P.QH):
        for x in range(P.W):
            near = any((x + a, qy + b) in mask for a in (-1, 0, 1) for b in (-1, 0, 1))
            if (x, qy) not in mask and (near or not reached[qy, x]):
                cv.set(x, qy, None)
                cv.fixed.pop((x, qy // 2), None)
    P.shadow(cv, mask)
    metal(cv, mask, -12 + t * 190)      # over in under half the loop, then gone
    s = Screen(80, ROWS)
    cv.onto(s)
    return s


def loop():
    saved = P.W, P.H, P.QH
    P.W, P.H, P.QH = 80, ROWS, ROWS * 2
    try:
        mask, beat = word(), tongues()
        return [frame(i / FRAMES, mask, beat) for i in range(FRAMES)]
    finally:
        P.W, P.H, P.QH = saved


def main():
    frames = loop()
    if sys.argv[1] == "--look":
        from PIL import Image
        shots = []
        for i in (0, 4, 8, 12, 24, 36):
            frames[i].png(sys.argv[2])
            shots.append(Image.open(sys.argv[2]).convert("RGB"))
        sheet = Image.new("RGB", (640 * 2 + 10, (ROWS * 16 + 10) * 3), (60, 60, 60))
        for i, im in enumerate(shots):
            sheet.paste(im, ((i % 2) * 650, (i // 2) * (ROWS * 16 + 10)))
        sheet.save(sys.argv[2])
        return
    out = bytearray(b"BTH1" + bytes((80, ROWS, FRAMES, FPS)))
    for s in frames:
        for row in s.cells:
            for ch, fg, bg in row:
                out += bytes((ch, fg | bg << 4))
    with open(sys.argv[1], "wb") as f:
        f.write(out)
    print("wrote", sys.argv[1], len(out), "bytes")


if __name__ == "__main__":
    main()
