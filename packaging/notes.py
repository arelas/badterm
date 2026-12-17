#!/usr/bin/env python3
"""Print one release's notes: its section of CHANGELOG.md, without the heading.

    python3 -I packaging/notes.py 1.0.0 [CHANGELOG.md]

The release job puts them on the release page, and github-release.py on
GitHub's copy. A version with no section prints nothing. Python 3, standard
library only.
"""
import os
import sys


def notes(version, text):
    out, inside = [], False
    for line in text.splitlines():
        if line.startswith("## "):
            if inside:
                break
            inside = line[3:].strip().lstrip("v") == version
            continue
        if inside:
            out.append(line)
    return "\n".join(out).strip()


if __name__ == "__main__":
    version = sys.argv[1].lstrip("v")
    path = sys.argv[2] if len(sys.argv) > 2 else os.path.join(os.path.dirname(__file__), "..", "CHANGELOG.md")
    try:
        with open(path, encoding="utf-8") as f:
            print(notes(version, f.read()))
    except FileNotFoundError:
        pass
