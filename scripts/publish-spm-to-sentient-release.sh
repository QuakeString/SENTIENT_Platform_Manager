#!/usr/bin/env bash
# Copyright © 2016-2026 The SENTIENT Authors
#
# Publish a Platform Manager release on the public download repository
# github.com/QuakeString/sentient-release as well, beside SENTIENT, the
# gateway and the mobile app, and point its README's Downloads table at it.
#
#   scripts/publish-spm-to-sentient-release.sh <version> [--replace]   e.g. 0.8.0-rc10
#
# --replace deletes an spm-v<version> release (and its tag) already there
# first: only to correct a broken publish of the same build.
#
# The installers are taken from this repository's release v<version> (built
# by .github/workflows/build-installers.yml), so run it once that release is
# complete. Tag spm-v<version>, title "SENTIENT Platform Manager <version>",
# notes from CHANGELOG.md (public: no PR links) with each file's SHA-256.
#
# It never becomes that repository's "Latest" release: SENTIENT Setup and the
# Platform Manager read releases/latest/download/manifest.json there, which
# must stay SENTIENT's: every Platform Manager release is published with
# make_latest=false. A final version (0.9.3) is a normal release, so the
# Stable channel of installed Platform Managers offers it; a -rc or nightly
# version is a pre-release (the Release candidate channel). After publishing,
# the script reads the release back and fails unless it has the right kind,
# Latest is the same SENTIENT release as before, and every file is there with
# the source release's digest.
#
# The files are downloaded into a temporary folder under TMPDIR (default
# /tmp, often a small tmpfs): the script checks the free space first.
# Needs GITHUB_TOKEN (repo scope), or a github.com credential in git.
set -euo pipefail
version=${1:?usage: $0 <version> [--replace]}
replace=false; [ "${2:-}" = "--replace" ] && replace=true
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
src=QuakeString/SENTIENT_Platform_Manager
dst=QuakeString/sentient-release
tag=spm-v$version
token=${GITHUB_TOKEN:-$(printf 'protocol=https\nhost=github.com\n\n' | git credential fill 2>/dev/null | sed -n 's/^password=//p')}
[ -n "$token" ] || { echo "no GitHub token (set GITHUB_TOKEN)" >&2; exit 2; }
# The token goes to curl in a private (0600) config file, never on its
# command line, where other users could read it in the process list.
authcfg=$(umask 077; mktemp)
trap 'rm -f "$authcfg"' EXIT
printf 'header = "Authorization: Bearer %s"\nheader = "Accept: application/vnd.github+json"\n' "$token" > "$authcfg"
auth=(-K "$authcfg")

python3 "$here/release-notes.py" check "$root/CHANGELOG.md" "$version"
latest_before=$(curl -fsS "${auth[@]}" "https://api.github.com/repos/$dst/releases/latest" | python3 -c 'import json,sys; print(json.load(sys.stdin)["tag_name"])')
case "$latest_before" in
  spm-*) echo "$dst's latest release is $latest_before, a Platform Manager release: set a SENTIENT release Latest first" >&2; exit 1 ;;
esac
if old=$(curl -fs "${auth[@]}" "https://api.github.com/repos/$dst/releases/tags/$tag"); then
  if ! $replace; then
    echo "$tag is already published on $dst; releases are immutable (--replace corrects a broken publish)." >&2; exit 1
  fi
  id=$(printf '%s' "$old" | python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')
  curl -fsS "${auth[@]}" -X DELETE "https://api.github.com/repos/$dst/releases/$id"
  curl -fsS "${auth[@]}" -X DELETE "https://api.github.com/repos/$dst/git/refs/tags/$tag" || true
  echo "removed the earlier $tag"
fi

work=$(mktemp -d)
trap 'rm -rf "$work" "$authcfg"' EXIT
curl -fsS "${auth[@]}" "https://api.github.com/repos/$src/releases/tags/v$version" > "$work/src.json"
python3 - "$work/src.json" > "$work/assets.tsv" <<'PY'
import json, sys
for a in json.load(open(sys.argv[1]))["assets"]:
    print(f'{a["name"]}\t{a["browser_download_url"]}')
PY
[ -s "$work/assets.tsv" ] || { echo "v$version on $src has no files yet" >&2; exit 1; }
# Every kind of download the release carries (build-installers.yml): a
# release missing one is not complete yet.
python3 - "$work/src.json" <<'PY'
import json, re, sys
names = [a["name"] for a in json.load(open(sys.argv[1]))["assets"]]
kinds = {
    "Windows installer": r"^SENTIENT-Setup-manager-.*\.exe$",
    "Linux binary": r"^SENTIENT-Setup-manager-.*-linux-x86_64$",
    "Arch package": r"\.pkg\.tar\.zst$",
    "Debian/Ubuntu package": r"_amd64\.deb$",
    "Fedora/RHEL/openSUSE package": r"\.x86_64\.rpm$",
    "AppImage": r"-x86_64\.AppImage$",
    "Flatpak bundle": r"-x86_64\.flatpak$",
}
missing = [k for k, p in kinds.items() if not any(re.search(p, n) for n in names)]
if missing:
    sys.exit("the source release lacks: " + ", ".join(missing))
PY
need=$(python3 -c 'import json,sys; print(sum(a["size"] for a in json.load(open(sys.argv[1]))["assets"]) // 1024 + 10240 + 400 * 1024)' "$work/src.json")
have=$(df -Pk "$work" | awk 'NR==2{print $4}')
[ "$have" -ge "$need" ] || { echo "$work has $((have / 1024)) MB free, the files need $((need / 1024)) MB: set TMPDIR to a folder on a bigger disk" >&2; exit 1; }
mkdir "$work/files"
while IFS=$'\t' read -r name url; do
  echo "downloading $name"
  # The public download address: the API asset address would need its own
  # Accept header, and with auth's JSON one it returns the asset's metadata.
  curl -fsSL -o "$work/files/$name" "$url"
done < "$work/assets.tsv"
# Each file must be what the source release says it is.
python3 - "$work/src.json" "$work/files" <<'PY'
import json, os, sys
for a in json.load(open(sys.argv[1]))["assets"]:
    got = os.path.getsize(os.path.join(sys.argv[2], a["name"]))
    if got != a["size"]:
        sys.exit(f'{a["name"]}: downloaded {got} bytes, the release says {a["size"]}')
PY

# Delta updates from the last releases (scripts/make-deltas.py), signed below
# like the installers. SENTIENT_DELTA_COUNT=0 leaves them out.
case "$version" in *-*) ;; *) "$here/make-deltas.py" manager "$version" "$work/files" || echo "warning: some or all delta updates are missing" >&2 ;; esac
deltas=()
for f in "$work"/files/*.delta; do [ -f "$f" ] && deltas+=("$f"); done

# Each installer signed with the release key: the Platform Manager refuses an
# unsigned one once a signed release exists (scripts/sign-release.sh). The
# AppImage too: it is a program people run as it is downloaded. The .deb,
# .rpm and Arch packages too: a Platform Manager installed from one updates
# itself with that kind of package (0.9.7 on) and checks it the same way.
# (The Flatpak bundle is checked by its SHA-256 below.)
installers=()
for f in "$work"/files/SENTIENT-Setup-manager-*; do case "$f" in *.delta) ;; *) installers+=("$f") ;; esac; done
"$here/sign-release.sh" "${installers[@]}" ${deltas[@]+"${deltas[@]}"} "$work"/files/*.AppImage \
  "$work"/files/*.pkg.tar.zst "$work"/files/*_amd64.deb "$work"/files/*.x86_64.rpm

notes=$(python3 "$here/release-notes.py" extract "$root/CHANGELOG.md" "$version" --public)
table=$'| File | Size | SHA-256 |\n|---|---|---|\n'
for f in "$work"/files/*; do
  n=$(basename "$f")
  case "$n" in *.minisig|*.delta) continue ;; esac
  table+="| \`$n\` | $(du -h "$f" | cut -f1) | \`$(sha256sum "$f" | cut -d' ' -f1)\` |"$'\n'
done
body="$notes"$'\n\n'"### Downloads"$'\n\n'"Windows: run \`SENTIENT-Setup-manager-*.exe\`. Linux: the \`.deb\` (Debian 12+, Ubuntu 22.04+), the \`.rpm\` (Fedora, RHEL, openSUSE), the Arch package, the AppImage, the Flatpak bundle, or the plain program \`SENTIENT-Setup-manager-*-linux-x86_64\`. The \`.delta\` files are for installed Platform Managers: they download only what changed."$'\n\n'"$table"
# A final version is a normal release, a -rc (or other suffix) a pre-release;
# never Latest either way (see the header).
case "$version" in *-*) pre=true ;; *) pre=false ;; esac
payload=$(python3 -c 'import json,sys; print(json.dumps({"tag_name": sys.argv[1], "target_commitish": "main", "name": "SENTIENT Platform Manager " + sys.argv[2], "body": sys.argv[3], "prerelease": sys.argv[4] == "true", "make_latest": "false"}))' "$tag" "$version" "$body" "$pre")
release=$(curl -fsS "${auth[@]}" -X POST "https://api.github.com/repos/$dst/releases" -d "$payload")
upload=$(printf '%s' "$release" | python3 -c 'import json,sys; print(json.load(sys.stdin)["upload_url"].split("{")[0])')
for f in "$work"/files/*; do
  n=$(basename "$f")
  echo "uploading $n"
  curl -fsS "${auth[@]}" -H "Content-Type: application/octet-stream" --data-binary "@$f" "$upload?name=$n" >/dev/null
done
echo "published: https://github.com/$dst/releases/tag/$tag"

# Read it back: a pre-release, Latest unchanged, every file with the
# source release's digest (and a signature beside each installer and the
# AppImage), and every kind of Linux package.
curl -fsS "${auth[@]}" "https://api.github.com/repos/$dst/releases/tags/$tag" > "$work/dst.json"
python3 - "$work/src.json" "$work/dst.json" "$pre" <<'PY'
import json, sys
src, dst = (json.load(open(p)) for p in sys.argv[1:3])
pre = sys.argv[3] == "true"
bad = []
if dst["prerelease"] != pre: bad.append("it is not a pre-release" if pre else "it is a pre-release (a final version must be a normal release)")
if dst["draft"]: bad.append("it is a draft")
got = {a["name"]: a for a in dst["assets"] if a["state"] == "uploaded"}
for a in src["assets"]:
    g = got.get(a["name"])
    if g is None: bad.append(f'{a["name"]} is missing')
    elif g["size"] != a["size"] or (a.get("digest") and g.get("digest") != a["digest"]):
        bad.append(f'{a["name"]} differs from the source release')
    signed = a["name"].startswith("SENTIENT-Setup-manager-") or a["name"].endswith((".AppImage", ".pkg.tar.zst", "_amd64.deb", ".x86_64.rpm"))
    if signed and a["name"] + ".minisig" not in got:
        bad.append(f'{a["name"]}.minisig is missing')
bad += [f"{n}.minisig is missing" for n in got if n.endswith(".delta") and n + ".minisig" not in got]
# Every kind of Linux package is there (the source check above, read back).
for kind in (".pkg.tar.zst", "_amd64.deb", ".x86_64.rpm", "-x86_64.AppImage", "-x86_64.flatpak"):
    if not any(n.endswith(kind) for n in got):
        bad.append(f'no *{kind} file')
if bad: sys.exit("published release is wrong: " + "; ".join(bad))
print(f'checked: {"pre-release" if pre else "normal release, not Latest"}, {len(got)} files match the source release')
PY
latest=$(curl -fsS "${auth[@]}" "https://api.github.com/repos/$dst/releases/latest" | python3 -c 'import json,sys; print(json.load(sys.stdin)["tag_name"])')
[ "$latest" = "$latest_before" ] || { echo "WARNING: $dst's latest release is now $latest, it was $latest_before" >&2; exit 1; }
echo "latest is still SENTIENT $latest"

"$here/update-sentient-release-readme.sh" spm "$tag"
