"""A screenshot (a BMP that sips made small) printed as letters, for a log:
a lightness ramp, and R G B C M Y for a cell whose color is strong. Enough
to see whether a window is there, the right way up, in its colors."""
import struct
import sys

data = open(sys.argv[1], "rb").read()
off = struct.unpack_from("<I", data, 10)[0]
w, h = struct.unpack_from("<ii", data, 18)
bpp = struct.unpack_from("<H", data, 28)[0] // 8
flip = h > 0  # bottom-up rows
h = abs(h)
stride = (w * bpp + 3) & ~3
ramp = " .:-=+*#%@"
for y in range(h):
    row = h - 1 - y if flip else y
    line = []
    for x in range(w):
        i = off + row * stride + x * bpp
        bl, g, r = data[i], data[i + 1], data[i + 2]
        hi, lo = max(r, g, bl), min(r, g, bl)
        if hi - lo > 90 and hi > 110:
            c = "R" if (r == hi and g < hi * 0.6 and bl < hi * 0.6) else \
                "G" if (g == hi and r < hi * 0.6 and bl < hi * 0.6) else \
                "B" if (bl == hi and r < hi * 0.6 and g < hi * 0.6) else \
                "C" if (r == lo) else "M" if (g == lo) else "Y"
        else:
            c = ramp[min(9, (r * 3 + g * 6 + bl) // 10 * 10 // 256)]
        line.append(c)
    print("|" + "".join(line) + "|")
