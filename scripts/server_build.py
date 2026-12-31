#!/usr/bin/env python3
# Copyright © 2016-2026 The SENTIENT Authors
"""Is a SENTIENT server program the one of this release?

    scripts/server_build.py <sentient-server[.exe]> <version> [<commit>]

The build writes its version and commit into the program. Exit 1, saying what
is wrong, when they are not in it. publish-sentient-release.sh asks for every
payload and image: the file name of a payload says nothing about the program
inside it.
"""
import re
import sys


def wrong(program, version, commit=""):
    """Why `program` (bytes) is not `version`, or "" when it is."""
    if not re.search(re.escape(version.encode()) + rb"(?![0-9])", program):
        base = re.escape(version.rsplit(".", 1)[0].encode())
        found = sorted({m.decode() for m in re.findall(base + rb"\.[0-9]{1,3}", program)})
        return f"is not {version}" + (f" (it says {', '.join(found)})" if found else "")
    if commit and commit.encode() not in program:
        return f"is {version}, but not built from commit {commit}"
    return ""


if __name__ == "__main__":
    if len(sys.argv) not in (3, 4):
        sys.exit(__doc__)
    with open(sys.argv[1], "rb") as f:
        why = wrong(f.read(), *sys.argv[2:])
    if why:
        sys.exit(f"{sys.argv[1]} {why}")
