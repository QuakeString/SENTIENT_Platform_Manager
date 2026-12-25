#!/usr/bin/env bash
# Copyright © 2016-2026 The SENTIENT Authors
#
# Refresh the Downloads table in github.com/QuakeString/sentient-release's
# README.md: the newest SENTIENT, Platform Manager, gateway and mobile app
# releases, each linked to its release page, and below it which gateway each
# SENTIENT needs (packaging/compatibility.json, also put there as
# compatibility.json, which the Platform Manager reads; never replaced by an
# older one). Run after publishing any of them (the publish scripts do). Arguments are ignored: the
# table is rebuilt from the release list. Needs GITHUB_TOKEN (repo scope),
# or a github.com credential in git.
set -euo pipefail
repo=QuakeString/sentient-release
token=${GITHUB_TOKEN:-$(printf 'protocol=https\nhost=github.com\n\n' | git credential fill 2>/dev/null | sed -n 's/^password=//p')}
[ -n "$token" ] || { echo "no GitHub token (set GITHUB_TOKEN)" >&2; exit 2; }
here=$(cd "$(dirname "$0")" && pwd)
TOKEN=$token REPO=$repo LIST="$here/../packaging/compatibility.json" python3 - <<'PY'
import base64, json, os, re, urllib.error, urllib.request

repo, token = os.environ["REPO"], os.environ["TOKEN"]
def api(path, method="GET", data=None):
    req = urllib.request.Request(f"https://api.github.com/repos/{repo}{path}", method=method,
                                 data=json.dumps(data).encode() if data is not None else None,
                                 headers={"Authorization": f"Bearer {token}", "Accept": "application/vnd.github+json"})
    with urllib.request.urlopen(req) as r:
        return json.load(r)

releases = [r for r in api("/releases?per_page=100") if not r["draft"]]
latest = api("/releases/latest")
def newest(prefix):
    # The API lists newest first.
    return next((r for r in releases if r["tag_name"].startswith(prefix)), None)

rows = []
def row(what, rel, about):
    if rel:
        rows.append(f"| {what} | [{rel['name'] or rel['tag_name']}]({rel['html_url']}) | {about} |")
row("SENTIENT", latest, "The platform for Windows and Linux; installed and updated by the Platform Manager. Docker: `quakestring/sentient`.")
row("SENTIENT Platform Manager", newest("spm-v"), "Installs, updates, backs up and manages SENTIENT (Windows installer, also in the [Microsoft Store](https://apps.microsoft.com/detail/9PP6JLZV7S2R); Linux .deb, .rpm, Arch, AppImage and Flatpak packages, and a plain binary). The Flatpak is for managing SENTIENT on other computers (remote management); installing or managing SENTIENT on this same computer needs the .deb, .rpm, AppImage or Arch package.")
row("SENTIENT Gateway", newest("gateway-"), "Connects field devices and PLCs to SENTIENT (Windows installer, Linux packages).")
row("SENTIENT mobile app", newest("SENTIENT-mobile-app-"), "Android app for SENTIENT dashboards and alarms.")
table = ("<!-- downloads:start -->\n## Downloads\n\n| Product | Latest | What it is |\n|---|---|---|\n"
         + "\n".join(rows) + "\n\nEvery release page lists its files with their SHA-256.\n<!-- downloads:end -->")

# The compatibility list first: the README's table is made from it.
num = lambda v: [int(p) for p in v.split(".")]
ours = open(os.environ["LIST"], encoding="utf-8").read()
try:
    there = api("/contents/compatibility.json")
    theirs = base64.b64decode(there["content"]).decode()
except urllib.error.HTTPError as e:
    if e.code != 404:
        raise
    there, theirs = None, None
if theirs is not None and num(json.loads(theirs)["checked_to"]) > num(json.loads(ours)["checked_to"]):
    print("compatibility.json: the one there knows a newer SENTIENT than this checkout's and stays")
    ours = theirs
if theirs == ours:
    print("compatibility.json: already current")
else:
    api("/contents/compatibility.json", "PUT", {"message": "Which gateway each SENTIENT needs", "content": base64.b64encode(ours.encode()).decode(),
                                                "branch": "main", **({"sha": there["sha"]} if there else {})})
    print("compatibility.json: updated")
table = table.replace("<!-- downloads:end -->", "\n## Which gateway for which SENTIENT\n\nAn older gateway connects too, but what the table names does not work with it.\n\n"
                      + "| SENTIENT | Gateway | Needed for |\n|---|---|---|\n"
                      + "\n".join(f"| {r['version']} or later | {r['gateway']} or later | {r['for']} |" for r in json.loads(ours)["sentient"])
                      + "\n<!-- downloads:end -->")

cur = api("/contents/README.md")
text = base64.b64decode(cur["content"]).decode()
if "<!-- downloads:start -->" in text:
    new = re.sub(r"<!-- downloads:start -->.*?<!-- downloads:end -->", lambda m: table, text, flags=re.S)
else:
    # After the opening paragraph.
    head, sep, rest = text.partition("\n\n")
    head2, sep2, rest2 = rest.partition("\n\n")
    new = head + sep + head2 + "\n\n" + table + "\n\n" + rest2
if new == text:
    print("README.md: Downloads table already current")
else:
    api("/contents/README.md", "PUT", {"message": "README: Downloads table", "content": base64.b64encode(new.encode()).decode(),
                                       "sha": cur["sha"], "branch": "main"})
    print("README.md: Downloads table updated")
PY
