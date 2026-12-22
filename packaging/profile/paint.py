"""When pictures reached the screen: a BADTERM_TRACE file (trace.rs), summed up.

argv: the trace, and how many seconds after its first bytes to begin and to
end (default 4 and 23). The numbers that say whether motion looks even:

- each refresh of the screen got 0, 1, or 2 and more new pictures;
- the gaps between pictures on the screen;
- how much of the board's motion (its packets) each refresh moved on by;
- how old the newest packet in a picture was when it showed (the delay)."""
import bisect
import collections
import statistics
import sys

ev = collections.defaultdict(list)
for line in open(sys.argv[1], errors="replace"):
    p = line.split()
    if len(p) < 2:
        continue
    try:
        ev[p[0]].append([float(x) if i < (len(p) if p[0] not in "MG" else 3) - 1 else x for i, x in enumerate(p[1:])])
    except ValueError:
        pass
if not ev["A"]:
    sys.exit("trace: nothing came in")
first = ev["A"][0][0]
lo = first + 1000 * float(sys.argv[2] if len(sys.argv) > 2 else 4)
hi = first + 1000 * float(sys.argv[3] if len(sys.argv) > 3 else 23)


def within(rows, i=0):
    return [r for r in rows if lo <= r[i] < hi]


def pct(v, q):
    v = sorted(v)
    return v[min(len(v) - 1, int(len(v) * q))] if v else float("nan")


def spread(v):
    return f"p50 {pct(v, .5):.1f}  p95 {pct(v, .95):.1f}  p99 {pct(v, .99):.1f}  worst {max(v):.1f} ms" if v else "none"


secs = (hi - lo) / 1000
arrived = [a[0] for a in ev["A"]]
came = within(ev["A"])
print(f"packets in          : {len(came) / secs:.1f}/s, gaps {spread([b[0] - a[0] for a, b in zip(came, came[1:])])}")
taken = ev["N"]
queued = [n[0] - a for a, n in zip(arrived, taken) if lo <= a < hi]
print(f"waited to be taken  : {spread(queued)} (off the line, to the main thread)")
print(f"taking one in       : {spread([n[1] for n in within(taken)])}")
draws = within(ev["D"])
print(f"drawing             : {spread([d[1] for d in draws])}, {sum(d[2] for d in draws) / secs:.1f} pictures/s")

shots = sorted(p for p in ev["P"] if lo <= p[0] < hi)
seen = sorted(p[1] for p in shots if p[1] > 0)
print(
    f"pictures            : {len(shots) / secs:.1f}/s handed over, {len(seen) / secs:.1f}/s on the screen; "
    f"{sum(p[1] == 0 for p in shots)} never shown, {sum(p[1] < 0 for p in shots)} not asked about"
)
ticks = [r[0] for r in within(ev["R"])]
if ticks:
    print(f"refreshes (link)    : {len(ticks) / secs:.1f}/s, gaps {spread([b - a for a, b in zip(ticks, ticks[1:])])}")
states = collections.Counter(int(s[1]) for s in within(ev["S"]))
if states:
    print(f"window (S lines)    : visible {states[1]}, not {states[0]}")
if len(seen) > 2:
    # One refresh's pictures say the same time (to within a fraction of it).
    times = [[seen[0], 1]]
    for t in seen[1:]:
        if t - times[-1][0] < 2.0:
            times[-1][1] += 1
        else:
            times.append([t, 1])
    gaps = [b[0] - a[0] for a, b in zip(times, times[1:])]
    print(f"gaps on the screen  : {spread(gaps)}")
    hist = collections.Counter(round(g / (1000 / 120)) for g in gaps)
    print("gaps, in 1/120 s    : " + "  ".join(f"{k}: {100 * v / len(gaps):.1f}%" for k, v in sorted(hist.items())[:12]))
    total = sum(max(1, round(g / (1000 / 120))) for g in gaps) + 1
    two = sum(n > 1 for _, n in times)
    print(
        f"new in a refresh    : none {100 * (total - len(times)) / total:.1f}%, one {100 * (len(times) - two) / total:.1f}%, "
        f"two or more {100 * two / total:.1f}% (of {total} at 1/120 s)"
    )
    # What each refresh moved on by, in the board's packets; and the delay.
    ends = [n[0] + n[1] for n in taken]
    starts = [d[0] for d in ev["D"]]
    upto, age, keys = {}, [], []
    for p in shots:
        if p[1] <= 0:
            continue
        i = bisect.bisect_right(starts, p[0]) - 1
        if i < 0:
            continue
        n = bisect.bisect_right(ends, starts[i])
        upto[p[1]] = max(upto.get(p[1], 0), n)
        if 0 < n <= len(arrived):
            age.append(p[1] - arrived[n - 1])
    seq = [upto[t] for t in sorted(upto)]
    steps = collections.Counter()
    last = None
    for (t, _), g in zip(times[1:], gaps):
        steps[0] += max(0, round(g / (1000 / 120)) - 1)
    for a, b in zip(seq, seq[1:]):
        steps[min(b - a, 6)] += 1
    n = sum(steps.values())
    print("packets a refresh   : " + "  ".join(f"{k}{'+' if k == 6 else ''}: {100 * v / n:.1f}%" for k, v in sorted(steps.items())))
    print(f"off the line, seen  : {spread(age)} (the newest packet in each picture)")
    print(f"handed over, seen   : {spread([p[1] - p[0] for p in shots if p[1] > 0])}")
# Without the screen's word: when pictures were handed over, and how long each packet waited for the one it is in.
done = sorted(d[0] + d[1] for d in ev["D"] if d[2] > 0)
mine = [t for t in done if lo <= t < hi]
print(f"gaps, handed over   : {spread([b - a for a, b in zip(mine, mine[1:])])}")
begun = sorted((d[0], d[0] + d[1]) for d in ev["D"])
wait = []
for a, n in zip(arrived, taken):
    if lo <= a < hi:
        i = bisect.bisect_left(begun, (n[0] + n[1], 0))
        if i < len(begun):
            wait.append(begun[i][1] - a)
print(f"in, to handed over  : {spread(wait)}, spread (sd) {statistics.pstdev(wait) if wait else 0:.1f} ms")
woke = [g[1] for g in within(ev["G"]) if g[2] == "woke"]
print(f"woken late          : {spread(woke)}, of {len(woke) / secs:.1f} timed wakes/s")
held = collections.Counter((int(u[1]), int(u[2])) for u in within(ev["U"]))
print("surfaces held       : " + (", ".join(f"{h} of {n} ({k}x)" for (h, n), k in sorted(held.items())) or "not said"))
stood = collections.Counter(tuple(int(x) for x in o[1:5]) for o in within(ev["O"]))
print("macOS ranks it      : " + (", ".join(f"role {r} nap {n} timers {t} cpu {c} ({k} s)" for (r, n, t, c), k in stood.items()) or "not said"))
print("covered             : " + (", ".join(f"{int(c[1])} at {(c[0] - first) / 1000:.2f} s" for c in ev["C"]) or "never said"))
for what, rows in (("away", ev["M"]), ("away", ev["G"])):
    worst = sorted((r for r in within(rows) if r[2] != "woke"), key=lambda r: -r[1])[:4]
    print(f"{what:20}: " + (", ".join(f"{r[1]:.1f} ms {r[2]} at {(r[0] - first) / 1000:.2f} s" for r in worst) or "never 1 ms"))
