"""A recording with sound files sent in it, as a BBS sends its sounds while a picture moves: made up, from no BBS's sounds.

argv: the recording, the one to write, the second to begin at, the cache folder BadTerm will keep them in, and how many files
that folder holds beforehand, as a caller's does who has called for a while. Between the board's frames, about 26 times a
second, goes either a small file whole (`C;S`, 6 KB) or 8 KB of a larger one (`C;Append`, 48 KB in all): some 7 files and
200 KB a second. Nothing is played: no `A;Queue` is ever sent."""
import base64
import os
import struct
import sys
import time

src, out, start, cache, held = sys.argv[1], sys.argv[2], float(sys.argv[3]) * 1000, sys.argv[4], int(sys.argv[5])
os.makedirs(cache, exist_ok=True)
now = int(time.time())
used, sums = [], []
for i in range(held):
    name = f"held{i:04d}.opus"
    with open(os.path.join(cache, name), "wb") as f:
        f.write(b"held" * 256)
    t = os.stat(os.path.join(cache, name)).st_mtime_ns
    used.append(f"{name}\t{now}\n")
    sums.append(f"{name}\t1024\t{t}\t{'0' * 32}\n")
if held:
    open(os.path.join(cache, ".used"), "w").writelines(used)
    open(os.path.join(cache, ".sums"), "w").writelines(sums)

SMALL, PIECE, WHOLE = 6144, 8192, 49152


def apc(body):
    return b"\x1b_SyncTERM:" + body + b"\x1b\\"


def uploads():
    n = 0
    while True:
        n += 1
        yield apc(b"C;S;small%04d.opus;" % n + base64.b64encode(b"s" * SMALL))
        for at in range(0, WHOLE, PIECE):
            yield apc(b"C;Append;large%04d.opus;%d;%d;" % (n, at, WHOLE) + base64.b64encode(b"l" * PIECE))


d = open(src, "rb").read()
i, frames, up, made = 0, 0, uploads(), bytearray()
while i + 8 <= len(d):
    m, n = struct.unpack("<II", d[i : i + 8])
    data = d[i + 8 : i + 8 + n]
    i += 8 + n
    made += struct.pack("<II", m, n) + data
    # (Not inside an escape sequence the packet leaves open: only after one that ends in a letter.)
    if m >= start and data[-1:].isalpha() and b"\x1b_" not in data[-200:]:
        frames += 1
        if frames % 4 == 0:
            u = next(up)
            made += struct.pack("<II", m, len(u)) + u
open(out, "wb").write(bytes(made))
print(f"mksound: {frames} frames, {frames // 4} uploads or pieces, {held} files held beforehand")
