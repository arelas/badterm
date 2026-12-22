"""A recording with sound files sent in it, as a BBS sends its sounds while a picture moves: made up, from no BBS's sounds.

argv: the recording, the one to write, the second to begin at, the cache folder BadTerm will keep them in, and how many files
that folder holds beforehand, as a caller's does who has called for a while. Between the board's frames, about 26 times a
second, goes either a small file whole (`C;S`, 6 KB) or 8 KB of a larger one (`C;Append`, 48 KB in all): some 7 files and
200 KB a second. Nothing is played: no `A;Queue` is ever sent.

A sixth argument, a file of `milliseconds bytes` lines, says instead when each file is whole and how large it is (a real
call's, say; over 64 KB is cut to that, so it is the files' number that is measured and not the line).

In its place, `list`: nothing is sent, and the held files are 16 KB each without BadTerm's own notes of them (as left by an
earlier BadTerm); 11.5 s in, the BBS asks which are held and their sums (`C;L`), and at 14 s again. Or `load`: at 11.5 s it
has a held WAV file of three minutes put in a slot, at 13 s a minute of a tone, at 14.5 s a short one over it. No slot is played.

(The files' names are made up, and what is in them is one letter.)"""
import base64
import os
import struct
import sys
import time

KIND = sys.argv[6] if len(sys.argv) > 6 and sys.argv[6] in ("list", "load") else ""
src, out, start, cache, held = sys.argv[1], sys.argv[2], float(sys.argv[3]) * 1000, sys.argv[4], int(sys.argv[5])
os.makedirs(cache, exist_ok=True)
now = int(time.time())
used, sums = [], []
for i in range(held):
    name = f"held{i:04d}.opus"
    with open(os.path.join(cache, name), "wb") as f:
        f.write(b"held" * (4096 if KIND == "list" else 256))
    t = os.stat(os.path.join(cache, name)).st_mtime_ns
    used.append(f"{name}\t{now}\n")
    sums.append(f"{name}\t1024\t{t}\t{'0' * 32}\n")
if KIND == "load":
    with open(os.path.join(cache, "long.wav"), "wb") as f:
        n = 180 * 48000 * 4
        f.write(b"RIFF" + struct.pack("<I", n + 36) + b"WAVEfmt " + struct.pack("<IHHIIHH", 16, 1, 2, 48000, 192000, 4, 16))
        f.write(b"data" + struct.pack("<I", n) + b"\x10\x00" * (n // 2))
if held and KIND != "list":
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


def theirs():
    """The sixth argument's files: whole up to 32 KB, else in two pieces."""
    for n, line in enumerate(open(sys.argv[6])):
        t, size = map(int, line.split())
        size = min(size, 65536)
        if size <= 32768:
            yield t, apc(b"C;S;call%04d.opus;" % n + base64.b64encode(b"c" * size))
            continue
        for at in range(0, size, 32768):
            piece = base64.b64encode(b"c" * min(32768, size - at))
            yield t, apc(b"C;Append;call%04d.opus;%d;%d;" % (n, at, size) + piece)


ASKED = {
    "list": [(10500, b"C;L;*"), (13000, b"C;L;*")],
    "load": [(10500, b"A;Load;S=1;long.wav"), (12000, b"A;Synth;S=1;W=SIN;F=440;T=60000"), (13500, b"A;Synth;S=1;W=SIN;F=440;T=10")],
}
call = [(t, apc(a)) for t, a in ASKED[KIND]] if KIND else list(theirs()) if len(sys.argv) > 6 else []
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
        while call and m >= start + 1000 + call[0][0]:
            u = call.pop(0)[1]
            made += struct.pack("<II", m, len(u)) + u
        if len(sys.argv) > 6:
            continue
        if frames % 4 == 0:
            u = next(up)
            made += struct.pack("<II", m, len(u)) + u
open(out, "wb").write(bytes(made))
sent = KIND or "a call's" if len(sys.argv) > 6 else frames // 4
print(f"mksound: {frames} frames, {sent} uploads or pieces, {held} files held beforehand")
