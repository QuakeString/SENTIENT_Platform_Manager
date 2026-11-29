#!/usr/bin/env python3
# Copyright © 2016-2026 The SENTIENT Authors
"""Merge WORK/<code>.done.json translations into app/locales.

    scripts/i18n_merge.py WORK [code ...]

Keeps a language's existing texts, adds the translated ones whose English
is still current (key in en_US) and whose {placeholders} and line breaks
match the English; writes the file in the English catalog's order.
A rejected text is reported and left out (it shows in English).
"""
import json
import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
LOC = os.path.join(ROOT, "app", "locales")
PH = re.compile(r"\{([A-Za-z0-9_]+)\}")


def ok(e, t):
    return isinstance(t, str) and t.strip() and sorted(PH.findall(e)) == sorted(PH.findall(t)) and e.count("\n") == t.count("\n")


def main():
    work = sys.argv[1]
    en = json.load(open(os.path.join(LOC, "locale.constant-en_US.json"), encoding="utf-8"))
    codes = sys.argv[2:] or sorted(f[:-10] for f in os.listdir(work) if f.endswith(".done.json"))
    for c in codes:
        p = os.path.join(LOC, f"locale.constant-{c}.json")
        have = json.load(open(p, encoding="utf-8")) if os.path.exists(p) else {}
        done = json.load(open(os.path.join(work, f"{c}.done.json"), encoding="utf-8"))
        bad = 0
        for k, v in done.items():
            if k in en and ok(en[k], v):
                have[k] = v
            elif k in en:
                bad += 1
        out = {k: have[k] for k in en if k in have}
        with open(p, "w", encoding="utf-8") as f:
            json.dump(out, f, ensure_ascii=False, indent=1)
            f.write("\n")
        print(f"{c}: {len(out)}/{len(en)} texts, {bad} rejected")


if __name__ == "__main__":
    main()
