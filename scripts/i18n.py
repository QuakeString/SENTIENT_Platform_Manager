#!/usr/bin/env python3
# Copyright © 2016-2026 The SENTIENT Authors
"""The Platform Manager's translations (app/src/i18n.rs).

    scripts/i18n.py extract
        writes app/locales/locale.constant-en_US.json from every t!("...")
        and en!("...") (a text kept English in the code, shown with tr_dyn)
        in app/src: {key: english}, in the order the texts appear in the code
        (translators see a page's texts together). The key is FNV-1a 64 of
        the English, as crate::i18n::key computes it.

    scripts/i18n.py status
        per language: texts translated, missing, and left over (a text whose
        English changed or went away; it is never shown).

    scripts/i18n.py prune
        drops the left-over texts from every language file.

The other languages use the same file shape and codes as SENTIENT, so its
scripts/translate-locales.py exports what is missing and merges (checking
placeholders) what is translated:

    SENTIENT/scripts/translate-locales.py --locales app/locales \\
        --languages-from SENTIENT/ui-ngx/src/assets/locale export WORK
    SENTIENT/scripts/translate-locales.py --locales app/locales \\
        --languages-from SENTIENT/ui-ngx/src/assets/locale merge WORK
"""
import json
import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SRC = os.path.join(ROOT, "app", "src")
LOCALES = os.path.join(ROOT, "app", "locales")
EN = os.path.join(LOCALES, "locale.constant-en_US.json")


def key(s):
    h = 0xCBF29CE484222325
    for b in s.encode("utf-8"):
        h ^= b
        h = (h * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return f"{h:016x}"


# t!(  then a (raw) string literal.
T = re.compile(r'\b(?:t|en)!\(\s*(r#*)?"')
ESC = {"n": "\n", "t": "\t", "r": "\r", "0": "\0", "\\": "\\", '"': '"', "'": "'"}


def literal(src, i, raw):
    """The value of the Rust string literal whose body starts at src[i];
    (value, index after the closing quote)."""
    if raw is not None:
        end = src.index('"' + "#" * (len(raw) - 1), i)
        return src[i:end], end + len(raw)
    out = []
    while True:
        c = src[i]
        if c == '"':
            return "".join(out), i + 1
        if c == "\\":
            n = src[i + 1]
            if n in ESC:
                out.append(ESC[n])
                i += 2
            elif n == "u":
                j = src.index("}", i)
                out.append(chr(int(src[i + 3 : j], 16)))
                i = j + 1
            elif n == "x":
                out.append(chr(int(src[i + 2 : i + 4], 16)))
                i += 4
            elif n == "\n":
                # Line continuation: the newline and the next line's
                # leading whitespace are dropped.
                i += 2
                while src[i] in " \t\n\r":
                    i += 1
            else:
                raise ValueError(f"unknown escape \\{n}")
        else:
            out.append(c)
            i += 1


def texts():
    found = {}
    for d, _, files in sorted(os.walk(SRC)):
        for f in sorted(files):
            if not f.endswith(".rs") or f == "i18n.rs":
                continue
            p = os.path.join(d, f)
            src = open(p, encoding="utf-8").read()
            for m in T.finditer(src):
                raw = m.group(1)
                try:
                    v, _ = literal(src, m.end(), raw)
                except (ValueError, IndexError) as e:
                    sys.exit(f"{os.path.relpath(p, ROOT)}: {e}")
                found.setdefault(key(v), v)
    # The settings catalog's group names, labels and help (crate::catalog
    # shows them through crate::i18n::tr_dyn).
    cat = json.load(open(os.path.join(ROOT, "app", "assets", "settings_catalog.json"), encoding="utf-8"))
    for g in cat["groups"]:
        for v in [g["name"]] + [x for s in g["settings"] for x in (s.get("label", ""), s.get("help", ""))]:
            if v:
                found.setdefault(key(v), v)
    return found


def load(p):
    return json.load(open(p, encoding="utf-8")) if os.path.exists(p) else {}


def save(p, d):
    with open(p, "w", encoding="utf-8") as f:
        json.dump(d, f, ensure_ascii=False, indent=2)
        f.write("\n")


def others():
    return sorted(f for f in os.listdir(LOCALES) if f.startswith("locale.constant-") and f.endswith(".json") and not f.endswith("en_US.json"))


def main():
    cmd = sys.argv[1] if len(sys.argv) > 1 else "status"
    os.makedirs(LOCALES, exist_ok=True)
    if cmd == "extract":
        t = texts()
        save(EN, t)
        print(f"{len(t)} texts -> {os.path.relpath(EN, ROOT)}")
    elif cmd == "status":
        en = load(EN)
        print(f"en_US: {len(en)} texts")
        for f in others():
            d = load(os.path.join(LOCALES, f))
            have = sum(1 for k in en if d.get(k))
            print(f"{f[16:-5]:8} {have:6} translated {len(en) - have:6} missing {sum(1 for k in d if k not in en):6} left over")
    elif cmd == "prune":
        en = load(EN)
        for f in others():
            p = os.path.join(LOCALES, f)
            d = load(p)
            save(p, {k: v for k, v in d.items() if k in en})
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
