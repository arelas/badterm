"""The CPU and BadTerm's frame costs of one measured run, summed up.

argv: cpu.txt (BadTerm's and the window server's CPU %, a line a second) and
the app's log (its "stats:" lines, one a second while measuring)."""
import re
import statistics
import sys

cpu = [tuple(map(float, line.split())) for line in open(sys.argv[1]) if line.strip()]
app = [c[0] for c in cpu]
ws = [c[1] for c in cpu]


def spread(v):
    if not v:
        return "none"
    return f"mean {statistics.mean(v):.1f}  median {statistics.median(v):.1f}  min {min(v):.1f}  max {max(v):.1f}"


print(f"CPU % BadTerm       : {spread(app)}")
print(f"CPU % WindowServer  : {spread(ws)}")
print("CPU % each second   : " + " ".join(f"{a:.0f}" for a in app))

STATS = re.compile(
    r"stats: (\d+) frames \+ (\d+) unchanged in ([\d.]+)s at (\d+)x(\d+); draw ([\d.]+)/([\d.]+) ms, "
    r"copy ([\d.]+)/([\d.]+) ms, present ([\d.]+)/([\d.]+) ms \(mean/worst\); rows copied ([\d.]+)%"
)
rows = [m.groups() for m in map(STATS.search, open(sys.argv[2], errors="replace")) if m]
# The seconds the CPU was measured in: the log's first lines are the connection's burst.
rows = rows[3:24]
if rows:
    secs = sum(float(r[2]) for r in rows)
    frames = sum(int(r[0]) for r in rows)
    same = sum(int(r[1]) for r in rows)

    def mean(i):
        # Weighted by frames: the mean over all the frames drawn.
        n = sum(int(r[0]) for r in rows) or 1
        return sum(float(r[i]) * int(r[0]) for r in rows) / n

    worst = lambda i: max(float(r[i]) for r in rows)  # noqa: E731
    print(
        f"frames              : {frames / secs:.1f}/s drawn, {same / secs:.1f}/s unchanged, at {rows[-1][3]}x{rows[-1][4]}"
    )
    print(
        f"a frame (mean/worst): draw {mean(5):.2f}/{worst(6):.2f} ms, copy {mean(7):.2f}/{worst(8):.2f} ms, "
        f"present {mean(9):.2f}/{worst(10):.2f} ms; rows copied {mean(11):.0f}%"
    )
    busy = frames / secs * (mean(5) + mean(7) + mean(9))
    print(f"main thread drawing : {busy / 10:.1f}% of a core (frames/s x the frame's three parts, the GPU's wait in it)")
    gpu = [m.groups() for m in map(re.compile(r"GPU ([\d.]+)/([\d.]+) ms").search, open(sys.argv[2], errors="replace")) if m]
    if gpu:
        gpu = gpu[3:24] or gpu
        print(f"the GPU's own time  : {sum(float(g[0]) for g in gpu) / len(gpu):.2f} ms a frame, worst {max(float(g[1]) for g in gpu):.2f}")
else:
    print("frames              : no stats lines")
