#!/usr/bin/env python3
# Copyright © 2016-2026 The SENTIENT Authors
"""Which gateway each SENTIENT needs (packaging/compatibility.json).

    scripts/compatibility.py check <SENTIENT version>   say what it needs; fails when
                                                        the file does not cover it yet

publish-sentient-release.sh runs `check` before it publishes, so a SENTIENT is
never released without someone having said which gateway it needs.
"""
import json
import os
import re
import sys

FILE = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "packaging", "compatibility.json")


def num(v):
    if not re.fullmatch(r"\d+(\.\d+)+", v):
        sys.exit(f"{FILE}: {v!r} is not a version")
    return [int(p) for p in v.split(".")]


def load():
    with open(FILE, encoding="utf-8") as f:
        d = json.load(f)
    rows = d["sentient"]
    for r in rows:
        if not r["for"].strip():
            sys.exit(f"{FILE}: SENTIENT {r['version']} does not say what the gateway is needed for")
    for new, old in zip(rows, rows[1:]):
        if num(new["version"]) <= num(old["version"]) or num(new["gateway"]) <= num(old["gateway"]):
            sys.exit(f"{FILE}: newest first, each SENTIENT with a newer gateway than the one below it ({new['version']}, {old['version']})")
    if num(rows[0]["version"]) > num(d["checked_to"]):
        sys.exit(f"{FILE}: checked_to is older than its newest entry")
    return d


def main():
    d = load()
    if sys.argv[1:2] == ["check"] and len(sys.argv) == 3:
        # A release candidate counts as its release.
        version = sys.argv[2].split("-")[0]
        if num(version) > num(d["checked_to"]):
            sys.exit(
                f"packaging/compatibility.json covers SENTIENT up to {d['checked_to']}, not {version}.\n"
                f"Does {version} need a newer gateway than before? If so, add an entry for it at the top;\n"
                f'either way set "checked_to" to "{version}", commit, and publish again.'
            )
        need = next((r for r in d["sentient"] if num(r["version"]) <= num(version)), None)
        print(f"SENTIENT {version} needs gateway {need['gateway']} or later ({need['for']})" if need else f"SENTIENT {version}: no gateway is named")
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
