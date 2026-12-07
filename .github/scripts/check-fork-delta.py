#!/usr/bin/env python3
"""Require an exact, explained manifest entry for every changed upstream path."""

import os
import re
from pathlib import Path
import subprocess
import sys


def git(*args):
    return subprocess.check_output(["git", *args])


def verify():
    root = Path(os.fsdecode(git("rev-parse", "--show-toplevel").rstrip(b"\n")))
    os.chdir(root)
    manifest = (root / "FORK_DELTA.md").read_text(encoding="utf-8")
    pins = re.findall(r"^Official Codex base: `([0-9a-f]{40})`$", manifest, re.MULTILINE)
    if len(pins) != 1:
        raise ValueError("FORK_DELTA.md must identify exactly one full official Codex base")
    (base,) = pins
    if os.environ.get("FORK_DELTA_BASE", base) != base:
        raise ValueError("FORK_DELTA.md base must match the workflow's pinned official revision")
    git("merge-base", "--is-ancestor", base, "HEAD")

    header = "| Upstream path | Reason |\n| --- | --- |"
    if manifest.count(header) != 1:
        raise ValueError("FORK_DELTA.md must contain one upstream-path table")
    listed = set()
    for line in manifest.split(header, 1)[1].splitlines():
        if not line.strip():
            continue
        match = re.fullmatch(r"\| `([^`\n]+)` \| ([^|]+) \|", line)
        if match is None or not match[2].strip():
            raise ValueError(f"invalid fork delta row: {line!r}")
        path = match[1]
        if path in listed:
            raise ValueError(f"duplicate fork delta row: {path!r}")
        listed.add(path)

    # A rename counts as deletion of the old upstream path plus an addition.
    # An addition alone is not a changed upstream path.
    changed = {
        os.fsdecode(path)
        for path in git(
            "diff", "--name-only", "--no-renames", "--diff-filter=DMTUXB", "-z", base, "--"
        ).split(b"\0")
        if path
    }
    missing, stale = changed - listed, listed - changed
    if missing or stale:
        for path in sorted(missing):
            print(f"unlisted upstream change: {path!r}", file=sys.stderr)
        for path in sorted(stale):
            print(f"entry has no upstream change: {path!r}", file=sys.stderr)
        return 1
    print(f"Fork delta verified: {len(changed)} upstream paths against {base}")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(verify())
    except (OSError, ValueError, subprocess.CalledProcessError) as exc:
        print(f"fork delta verification failed: {exc}", file=sys.stderr)
        sys.exit(1)
