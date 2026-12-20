"""macOS `sample` output, summed up: where the busy time went.

argv: the sample file, and how many seconds it sampled (at 1 ms a sample, so
1000 samples a second are one core). Threads waiting (in the kernel's wait
calls) are left out: what is listed is work."""
import re
import sys

text = open(sys.argv[1], errors="replace").read()
seconds = float(sys.argv[2])
WAITS = (
    "mach_msg2_trap",
    "__workq_kernreturn",
    "semaphore_wait_trap",
    "__recvfrom",
    "__psynch_cvwait",
    "__semwait_signal",
    "kevent",
    "__select",
    "__ulock_wait",
    "__psynch_mutexwait",
    "poll",
    "__read_nocancel",
)



def rust_name(name):
    """A Rust v0 symbol (`_R...`) as its path's last three names."""
    if not name.startswith("_R"):
        return name
    s, i, parts = name[2:], 0, []
    while i < len(s):
        c = s[i]
        if c.isdigit():
            j = i
            while j < len(s) and s[j].isdigit():
                j += 1
            n = int(s[i:j])
            j += s[j : j + 1] == "_"
            parts.append(s[j : j + n])
            i = j + n
        elif c in "sB":
            # A disambiguator or a back reference: up to its "_".
            k = s.find("_", i)
            i = len(s) if k < 0 else k + 1
        else:
            i += 1
    return "::".join(parts[-3:]) or name


# Self time by function, all threads together.
top = text.split("Sort by top of stack", 1)
work = []
if len(top) == 2:
    for line in top[1].splitlines()[1:]:
        m = re.match(r"\s+(.+?)\s+\(in ([^)]+)\)\s+(\d+)\s*$", line)
        if not m:
            if line.strip() == "" and work:
                break
            continue
        name, lib, n = m.group(1), m.group(2), int(m.group(3))
        if not name.startswith(WAITS):
            work.append((n, name, lib))
total = sum(n for n, _, _ in work)
core = 1000 * seconds
print(f"sample: busy {total / core * 100:.0f}% of a core in all; the heaviest functions (self time, % of a core):")
for n, name, lib in sorted(work, reverse=True)[:16]:
    print(f"  {n / core * 100:5.1f}%  {rust_name(name)[:90]}  ({lib})")

# Threads: their samples, to see how many work.
threads = re.findall(r"^\s+(\d+)\s+(Thread_\d+.*)$", text, re.M)
busy_threads = [(int(n), t.strip()) for n, t in threads]
print(f"sample: {len(busy_threads)} threads seen; those in most samples:")
for n, t in sorted(busy_threads, reverse=True)[:8]:
    print(f"  {n:6d}  {t[:100]}")
