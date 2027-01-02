#!/usr/bin/env bash
# Publish a SENTIENT release to github.com/QuakeString/sentient-release, where
# SENTIENT Setup and the Platform Manager download it from.
#
#   scripts/publish-sentient-release.sh <version> <folder> --changelog <SENTIENT/CHANGELOG.md> [--docker-image <image>] [--commit <sha>]
#   scripts/publish-sentient-release.sh <version> <folder> [--notes "<text>"] [--docker-image <image>] [--commit <sha>]
#     --changelog: the release notes are that version's section of SENTIENT's
#     CHANGELOG.md, without PR links (scripts/release-notes.py); the section
#     must exist, with a summary, or nothing is published. The summary is the
#     manifest's "notes". --notes "<text>" is the old one-paragraph form.
#   scripts/publish-sentient-release.sh <version> <folder> --add [--docker-image <image>] [--commit <sha>]
#     (add files for another system to a published release: only files it
#      does not have yet, never replacing one; its manifest is extended)
#   scripts/publish-sentient-release.sh <version> <folder> --deltas
#     (make the delta updates a published release does not have yet and add
#      them. The other two forms do this by themselves at the end.)
#
# <folder> holds the release files (any of):
#   sentient-payload-windows-x86_64.tar           Windows x64 (or sentient-payload.tar:
#                                                 uploaded under both names)
#   postgresql-18.6-1-windows-x64-binaries.zip    PostgreSQL for Windows
#   timescaledb-postgresql-18-windows-amd64.zip   TimescaleDB for it
#   vc_redist.x64.exe                             Visual C++ runtime
#   sentient-payload-linux-x86_64.tar             Linux x86_64
#   sentient-payload-linux-aarch64.tar            Linux arm64
# A manifest.json listing each with its size and SHA-256 is written and
# uploaded with them. It also lists, under "binaries", the SHA-256 of the
# server program inside each payload (bin/sentient-server[.exe]) and, with
# --docker-image, inside that image: the hash a running SENTIENT reports, which
# the license server registers as a known build. Each Linux payload's artifact
# entry also gets "min_glibc": the highest non-weak GLIBC_x.y any ELF program
# in its bin/ needs (scripts/elf-min-glibc.sh), the oldest glibc it runs on.
# Every one of these server programs must carry <version>, and with --commit
# also that build commit: a payload with another release's program is refused
# (4.4.3.35 for Windows first went out with the server of 4.4.3.34).
# Each payload also goes out in the smaller forms the Platform Manager takes
# first (scripts/make-deltas.py): zstd-compressed, and as delta updates from
# the last releases; the payload's manifest entry lists them ("packed",
# "deltas"). SENTIENT_DELTA_COUNT=0 leaves the delta updates out.
# The release is published before its delta updates are made: they take some
# 25 minutes, and the Platform Manager offers a version, for Docker too, only
# once its release is public. Until they are added an update downloads the
# compressed payload.
# The release becomes "latest". A version that is already
# published is refused: releases are immutable, publish a new version.
# Needs GITHUB_TOKEN (repo scope), or a github.com credential in git.
set -euo pipefail
version=${1:?version, e.g. 4.3.0.49}
dir=${2:?folder with the release files}
notes=""
changelog=""
add=false
deltas=false
docker_image=""
commit=""
shift 2
while [ $# -gt 0 ]; do
  case "$1" in
    --notes) notes=${2:-}; shift 2 ;;
    --changelog) changelog=${2:?--changelog needs the CHANGELOG.md path}; shift 2 ;;
    --add) add=true; shift ;;
    --deltas) deltas=true; shift ;;
    --commit) commit=${2:?--commit needs the full commit of the release}; shift 2 ;;
    --docker-image) docker_image=${2:?--docker-image needs an image}; shift 2 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
here=$(cd "$(dirname "$0")" && pwd)
# Which gateway this SENTIENT needs is said before it is released.
"$here/compatibility.py" check "$version"
body_notes=""
if [ -n "$changelog" ]; then
  python3 "$here/release-notes.py" check "$changelog" "$version" || exit 1
  notes=$(python3 "$here/release-notes.py" extract "$changelog" "$version" --public --summary)
  body_notes=$(python3 "$here/release-notes.py" extract "$changelog" "$version" --public)
elif [ -z "$notes" ] && ! $add && ! $deltas; then
  echo "warning: no --changelog: the release gets no proper notes" >&2
fi
repo=QuakeString/sentient-release
# (Another address: a test of this script.)
api=${SENTIENT_RELEASE_API:-https://api.github.com/repos/$repo}
site=${SENTIENT_RELEASE_SITE:-https://github.com/$repo/releases/download}
token=${GITHUB_TOKEN:-$(printf 'protocol=https\nhost=github.com\n\n' | git credential fill 2>/dev/null | sed -n 's/^password=//p')}
[ -n "$token" ] || { echo "no GitHub token (set GITHUB_TOKEN)" >&2; exit 2; }
# The token goes to curl in a private (0600) config file, never on its
# command line, where other users could read it in the process list.
authcfg=$(umask 077; mktemp)
trap 'rm -f "$authcfg"' EXIT
printf 'header = "Authorization: Bearer %s"\nheader = "Accept: application/vnd.github+json"\n' "$token" > "$authcfg"
auth=(-K "$authcfg")

existing=$(curl -fs "${auth[@]}" "$api/releases/tags/$version" || true)
if [ -n "$existing" ] && ! $add && ! $deltas; then
  echo "$version is already published; releases are immutable (use --add for another system's files)." >&2; exit 1
fi
if [ -z "$existing" ] && { $add || $deltas; }; then
  echo "$version is not published yet; publish it first." >&2; exit 1
fi

# One release file up.
put() {
  echo "uploading $1 ($(du -h "$dir/$1" | cut -f1))"
  curl -fsS "${auth[@]}" -H "Content-Type: application/octet-stream" --data-binary "@$dir/$1" "$upload?name=${2:-$1}"
}

# The published release's manifest replaced by $dir/manifest.json, signed.
# The new pair goes up under other names first and is then renamed, so the
# release is without a manifest for a moment only.
replace_manifest() {
  local asset old new ids=()
  "$here/sign-release.sh" "$dir/manifest.json"
  for asset in manifest.json.minisig manifest.json; do
    new=$(put "$asset" "new-$asset" | sed 1d | python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')
    old=$(curl -fsS "${auth[@]}" "$api/releases/tags/$version" | python3 -c 'import json,sys; print(next((a["id"] for a in json.load(sys.stdin)["assets"] if a["name"]==sys.argv[1]), ""))' "$asset")
    ids+=("$asset:$old:$new")
  done
  for asset in "${ids[@]}"; do
    IFS=: read -r asset old new <<< "$asset"
    [ -z "$old" ] || curl -fsS "${auth[@]}" -X DELETE "$api/releases/assets/$old"
    curl -fsS "${auth[@]}" -X PATCH "$api/releases/assets/$new" -d "{\"name\": \"$asset\"}" >/dev/null
  done
}

if $deltas; then
  upload=$(printf '%s' "$existing" | python3 -c 'import json,sys; print(json.load(sys.stdin)["upload_url"].split("{")[0])')
  curl -fsSL "$site/$version/manifest.json" -o "$dir/manifest.old.json"
  t=$(mktemp -d -p "$dir" .ways.XXXXXX)
  trap 'rm -rf "$t"; rm -f "$authcfg"' EXIT
  # The published payloads without delta updates that are in <folder>, with
  # the compressed form that was published.
  python3 - "$dir" "$t" <<'PY'
import hashlib, json, os, sys
d, t = sys.argv[1:]
def sha(p):
    h = hashlib.sha256()
    with open(p, 'rb') as f:
        for b in iter(lambda: f.read(1 << 20), b''):
            h.update(b)
    return h.hexdigest()
for a in json.load(open(os.path.join(d, "manifest.old.json")))["artifacts"]:
    pair = [a, a["packed"]] if a.get("packed") and not a.get("deltas") else []
    if pair and all(os.path.isfile(os.path.join(d, x["file"])) for x in pair):
        for x in pair:
            if sha(os.path.join(d, x["file"])) != x["sha256"]:
                sys.exit(f"{x['file']} in {d} is not the published one. Nothing was added.")
            os.link(os.path.join(d, x["file"]), os.path.join(t, x["file"]))
PY
  if ! ls "$t"/*.tar >/dev/null 2>&1; then
    echo "no payload in $dir needs delta updates"; rm -f "$dir/manifest.old.json"; exit 0
  fi
  "$here/make-deltas.py" sentient "$version" "$t"
  python3 - "$dir" "$t" > "$dir/manifest.json" <<'PY'
import json, os, sys
d, t = sys.argv[1:]
m = json.load(open(os.path.join(d, "manifest.old.json")))
ways = json.load(open(os.path.join(t, "ways.json")))
for a in m["artifacts"]:
    if ways.get(a["file"], {}).get("deltas"):
        a["deltas"] = ways[a["file"]]["deltas"]
print(json.dumps(m, indent=2))
PY
  made=()
  for f in "$t"/*.delta; do
    [ -f "$f" ] && mv -f "$f" "$dir/" && made+=("$(basename "$f")")
  done
  rm -f "$dir/manifest.old.json"
  [ ${#made[@]} -gt 0 ] || { echo "warning: no delta update could be made" >&2; exit 1; }
  for f in "${made[@]}"; do
    # Left by a run that stopped before the manifest: the same name again.
    old=$(printf '%s' "$existing" | python3 -c 'import json,sys; print(next((a["id"] for a in json.load(sys.stdin)["assets"] if a["name"]==sys.argv[1]), ""))' "$f")
    [ -z "$old" ] || curl -fsS "${auth[@]}" -X DELETE "$api/releases/assets/$old"
    put "$f" | sed -n 1p
  done
  replace_manifest
  echo "added to https://github.com/$repo/releases/tag/$version: ${#made[@]} delta updates"
  exit 0
fi

# After a release or an addition is public: its delta updates.
add_deltas() {
  [ "${SENTIENT_DELTA_COUNT:-}" = 0 ] && return 0
  "$here/publish-sentient-release.sh" "$version" "$dir" --deltas ||
    echo "warning: $version is published without (all) delta updates; try again: $0 $version $dir --deltas" >&2
}

# The Windows payload is uploaded under both names, one file: its name from
# 4.4.1.3 on (the Platform Manager from 0.9.5 asks for it first) and the
# old one (older Platform Managers know only that). Either in $dir will do.
if [ -f "$dir/sentient-payload-windows-x86_64.tar" ] && [ ! -f "$dir/sentient-payload.tar" ]; then
  ln -f "$dir/sentient-payload-windows-x86_64.tar" "$dir/sentient-payload.tar"
elif [ -f "$dir/sentient-payload.tar" ] && [ ! -f "$dir/sentient-payload-windows-x86_64.tar" ]; then
  ln -f "$dir/sentient-payload.tar" "$dir/sentient-payload-windows-x86_64.tar"
fi
if [ -f "$dir/sentient-payload.tar" ] && ! cmp -s "$dir/sentient-payload.tar" "$dir/sentient-payload-windows-x86_64.tar"; then
  echo "sentient-payload.tar and sentient-payload-windows-x86_64.tar differ in $dir: keep one of them" >&2; exit 1
fi

files=()
for f in sentient-payload-windows-x86_64.tar sentient-payload.tar postgresql-18.6-1-windows-x64-binaries.zip timescaledb-postgresql-18-windows-amd64.zip \
         vc_redist.x64.exe sentient-payload-linux-x86_64.tar sentient-payload-linux-aarch64.tar; do
  [ -f "$dir/$f" ] && files+=("$f")
done
[ ${#files[@]} -gt 0 ] || { echo "no release files in $dir" >&2; exit 1; }

# The Windows programs are code-signed (scripts/sign-sentient-payload.sh)
# whenever this machine has the code-signing certificate: an unsigned
# Windows server is refused then. SENTIENT_ALLOW_UNSIGNED=1 publishes it
# anyway (say why in the notes).
if [ -f "$dir/sentient-payload.tar" ]; then
  pfx=${SENTIENT_CODESIGN_PFX:-$HOME/.sentient-keys/codesign-selfsigned-2026-11/codesign.pfx}
  if [ -f "$pfx" ] && [ "${SENTIENT_ALLOW_UNSIGNED:-}" != 1 ]; then
    "$here/sign-sentient-payload.sh" --check "$dir/sentient-payload.tar" ||
      { echo "sentient-payload.tar has unsigned programs: run scripts/sign-sentient-payload.sh $dir/sentient-payload.tar first" >&2; exit 1; }
  elif [ ! -f "$pfx" ]; then
    echo "warning: no code-signing certificate here ($pfx): the Windows programs are not checked for a signature" >&2
  fi
fi

# SHA-256 of the server program in each payload and the Docker image, as
# JSON lines {"platform", "sha256"}. Read straight from the tar, nothing is
# unpacked to disk.
binaries=$(python3 - "$dir" "$here" "$version" "$commit" <<'PY'
import hashlib, json, os, sys, tarfile
d = sys.argv[1]
sys.path.insert(0, sys.argv[2])
sys.dont_write_bytecode = True
from server_build import wrong
payloads = {
    "sentient-payload.tar": ("windows-x86_64", "bin/sentient-server.exe"),
    "sentient-payload-linux-x86_64.tar": ("linux-x86_64", "bin/sentient-server"),
    "sentient-payload-linux-aarch64.tar": ("linux-aarch64", "bin/sentient-server"),
}
for name, (platform, member) in payloads.items():
    path = os.path.join(d, name)
    if not os.path.isfile(path):
        continue
    with tarfile.open(path) as tar:
        entry = next((m for m in tar if m.isfile() and m.name.lstrip("./") == member), None)
        if entry is None:
            sys.exit(f"{name}: no {member} inside")
        program = tar.extractfile(entry).read()
    why = wrong(program, sys.argv[3], sys.argv[4])
    if why:
        sys.exit(f"{name}: {member} {why}. Nothing was published.")
    print(json.dumps({"platform": platform, "sha256": hashlib.sha256(program).hexdigest()}))
PY
)
if [ -n "$docker_image" ]; then
  # Every architecture the image is published for (a multi-arch tag lists
  # several; a local-only image has just its own). For each: a stopped
  # throwaway container of that platform, just to copy the binary out.
  arches=$(docker buildx imagetools inspect --raw "$docker_image" 2>/dev/null | python3 -c 'import json,sys
m = json.load(sys.stdin)
print(" ".join(sorted({x["platform"]["architecture"] for x in m.get("manifests", []) if x.get("platform", {}).get("os") == "linux"})))' 2>/dev/null || true)
  [ -n "$arches" ] || arches=$(docker image inspect --format '{{.Architecture}}' "$docker_image")
  for arch in $arches; do
    docker pull -q --platform "linux/$arch" "$docker_image" >/dev/null 2>&1 || true
    cid=$(docker create --platform "linux/$arch" "$docker_image")
    tmp=$(mktemp)
    docker cp "$cid:/usr/share/sentient/bin/sentient-server" "$tmp" >/dev/null && docker rm "$cid" >/dev/null || { docker rm "$cid" >/dev/null; rm -f "$tmp"; exit 1; }
    "$here/server_build.py" "$tmp" "$version" "$commit" || { echo "$docker_image ($arch) is not this release. Nothing was published." >&2; rm -f "$tmp"; exit 1; }
    case "$arch" in amd64) name=x86_64 ;; arm64) name=aarch64 ;; *) name=$arch ;; esac
    binaries+=$'\n'$(python3 -c 'import hashlib,json,sys; print(json.dumps({"platform": "docker-linux-" + sys.argv[2], "sha256": hashlib.sha256(open(sys.argv[1], "rb").read()).hexdigest()}))' "$tmp" "$name")
    rm -f "$tmp"
  done
fi
printf '%s\n' "$binaries" | sed '/^$/d' > "$dir/binaries.jsonl"

# min_glibc of each Linux payload, as JSON lines {"file", "min_glibc"}. Only
# bin/ is unpacked, into a temporary folder next to the release files (not
# /tmp: the programs are hundreds of MB).
: > "$dir/glibc.jsonl"
for f in sentient-payload-linux-x86_64.tar sentient-payload-linux-aarch64.tar; do
  [ -f "$dir/$f" ] || continue
  t=$(mktemp -d -p "$dir" .glibc.XXXXXX)
  members=$(tar -tf "$dir/$f" | grep -E '^(\./)?bin/[^/]+$' || true)
  [ -n "$members" ] || { rm -rf "$t"; echo "$f: nothing in bin/" >&2; exit 1; }
  # shellcheck disable=SC2086
  tar -xf "$dir/$f" -C "$t" $members
  v=$("$here/elf-min-glibc.sh" "$t"/bin/* || true)
  rm -rf "$t"
  [ -n "$v" ] || { echo "$f: could not read the glibc version its programs need (readelf installed?)" >&2; exit 1; }
  echo "$f: needs glibc $v"
  python3 -c 'import json,sys; print(json.dumps({"file": sys.argv[1], "min_glibc": sys.argv[2]}))' "$f" "$v" >> "$dir/glibc.jsonl"
done

# The compressed payloads that go up (ways.json: file -> how). The delta
# updates follow once the release is public (add_deltas).
make_ways() {
  local list=() f
  rm -f "$dir"/*.from-*.delta "$dir"/sentient-payload-*.tar.zst "$dir/ways.json"
  local t; t=$(mktemp -d -p "$dir" .ways.XXXXXX)
  for f in "$@"; do
    case "$f" in sentient-payload-*.tar) ln "$dir/$f" "$t/$f"; list+=("$f") ;; esac
  done
  echo '{}' > "$t/ways.json"
  # Without them the release is complete all the same.
  [ ${#list[@]} -eq 0 ] || SENTIENT_DELTA_COUNT=0 "$here/make-deltas.py" sentient "$version" "$t" ||
    { echo "warning: no compressed payloads in this release, and no delta updates" >&2; rm -f "$t"/*.zst "$t"/*.delta; echo '{}' > "$t/ways.json"; }
  smaller=()
  for f in "$t"/*.tar.zst "$t"/*.delta; do
    [ -f "$f" ] && smaller+=("$(basename "$f")") && mv "$f" "$dir/"
  done
  mv "$t/ways.json" "$dir/ways.json"
  rm -rf "$t"
}

if $add; then
  have=$(printf '%s' "$existing" | python3 -c 'import json,sys; print(" ".join(a["name"] for a in json.load(sys.stdin)["assets"]))')
  new=()
  for f in "${files[@]}"; do
    case " $have " in *" $f "*) echo "skipping $f: the release already has it" ;; *) new+=("$f") ;; esac
  done
  [ ${#new[@]} -gt 0 ] || { echo "nothing to add" >&2; exit 1; }
  make_ways "${new[@]}"
  curl -fsSL "$site/$version/manifest.json" -o "$dir/manifest.old.json"
  python3 - "$version" "$dir" "$repo" "${new[@]}" > "$dir/manifest.json" <<'PY'
import hashlib, json, os, sys
version, d, repo, *files = sys.argv[1:]
m = json.load(open(os.path.join(d, "manifest.old.json")))
def sha(p):
    h = hashlib.sha256()
    with open(p, 'rb') as f:
        for b in iter(lambda: f.read(1 << 20), b''):
            h.update(b)
    return h.hexdigest()
glibc = {g["file"]: g["min_glibc"] for g in map(json.loads, open(os.path.join(d, "glibc.jsonl")))}
ways = json.load(open(os.path.join(d, "ways.json")))
for f in files:
    a = {"file": f, "url": f"https://github.com/{repo}/releases/download/{version}/{f}",
         "sha256": sha(os.path.join(d, f)), "size": os.path.getsize(os.path.join(d, f))}
    if f in glibc:
        a["min_glibc"] = glibc[f]
    a.update(ways.get(f, {}))
    m["artifacts"].append(a)
# Top level too: what SPM 0.9.3+ reads (Manifest.min_glibc) is the x86_64
# Linux payload's.
if "sentient-payload-linux-x86_64.tar" in glibc:
    m["min_glibc"] = glibc["sentient-payload-linux-x86_64.tar"]
known = {b["sha256"] for b in m.get("binaries", [])}
for line in open(os.path.join(d, "binaries.jsonl")):
    b = json.loads(line)
    if b["sha256"] not in known:
        m.setdefault("binaries", []).append(b)
        known.add(b["sha256"])
print(json.dumps(m, indent=2))
PY
  upload=$(printf '%s' "$existing" | python3 -c 'import json,sys; print(json.load(sys.stdin)["upload_url"].split("{")[0])')
  for f in "${new[@]}" ${smaller[@]+"${smaller[@]}"}; do
    put "$f" | sed -n 1p
  done
  # The manifest last: until it lists the new files nobody downloads them.
  # Its signature goes with it (the old one would not match the new manifest).
  replace_manifest
  rm -f "$dir/manifest.old.json" "$dir/binaries.jsonl" "$dir/glibc.jsonl" "$dir/ways.json"
  echo "added to https://github.com/$repo/releases/tag/$version: ${new[*]}"
  add_deltas
  exit 0
fi

make_ways "${files[@]}"
# manifest.json: what Setup reads to know what to download and how to check it.
python3 - "$version" "$dir" "$repo" "$notes" "${files[@]}" > "$dir/manifest.json" <<'PY'
import hashlib, json, os, sys, datetime
version, d, repo, notes, *files = sys.argv[1:]
def sha(p):
    h = hashlib.sha256()
    with open(p, 'rb') as f:
        for b in iter(lambda: f.read(1 << 20), b''):
            h.update(b)
    return h.hexdigest()
arts = [{
    "file": f,
    "url": f"https://github.com/{repo}/releases/download/{version}/{f}",
    "sha256": sha(os.path.join(d, f)),
    "size": os.path.getsize(os.path.join(d, f)),
} for f in files]
glibc = {g["file"]: g["min_glibc"] for g in map(json.loads, open(os.path.join(d, "glibc.jsonl")))}
ways = json.load(open(os.path.join(d, "ways.json")))
for a in arts:
    if a["file"] in glibc:
        a["min_glibc"] = glibc[a["file"]]
    a.update(ways.get(a["file"], {}))
binaries = [json.loads(line) for line in open(os.path.join(d, "binaries.jsonl"))]
out = {"product": "SENTIENT", "version": version,
       "released": datetime.date.today().isoformat(), "notes": notes,
       "artifacts": arts, "binaries": binaries}
# Top level too: what SPM 0.9.3+ reads (Manifest.min_glibc) is the x86_64
# Linux payload's.
if "sentient-payload-linux-x86_64.tar" in glibc:
    out["min_glibc"] = glibc["sentient-payload-linux-x86_64.tar"]
print(json.dumps(out, indent=2))
PY
rm -f "$dir/binaries.jsonl" "$dir/glibc.jsonl" "$dir/ways.json"
echo "manifest:"; cat "$dir/manifest.json"
# Signed with the release key (scripts/sign-release.sh): the Platform Manager
# checks it before it downloads anything the manifest lists.
"$here/sign-release.sh" "$dir/manifest.json"

# The release page: the changelog section, then what to download.
if [ -n "$body_notes" ]; then
  downloads="### Downloads"$'\n'
  for f in "${files[@]}"; do
    case "$f" in
      sentient-payload-windows-x86_64.tar) downloads+="- Windows x64: \`$f\` (also as \`sentient-payload.tar\` for Platform Managers before 0.9.5), with PostgreSQL 18.6, TimescaleDB and the VC++ runtime"$'\n' ;;
      sentient-payload-linux-x86_64.tar) downloads+="- Linux x86_64: \`$f\`"$'\n' ;;
      sentient-payload-linux-aarch64.tar) downloads+="- Linux arm64: \`$f\`"$'\n' ;;
    esac
  done
  [ -n "$docker_image" ] && downloads+="- Docker: \`$docker_image\`"$'\n'
  downloads+="- The \`.tar.zst\` files are the same packages compressed, and the \`.delta\` files what changed since an earlier release: the Platform Manager picks the smallest one by itself."$'\n'
  downloads+="- \`manifest.json\` lists every file with its SHA-256, and \`manifest.json.minisig\` is its signature (minisign, the key in the Platform Manager's packaging/release-signing.pub). Install and update with the SENTIENT Platform Manager."
  body_notes+=$'\n\n'"$downloads"
fi
# A draft until every file is there: Setup and the Platform Manager read the
# latest release, which must never be one without its files.
body=$(python3 -c 'import json,sys; print(json.dumps({"tag_name": sys.argv[1], "target_commitish": "main", "name": "SENTIENT " + sys.argv[1], "body": sys.argv[3] or sys.argv[2] or "SENTIENT " + sys.argv[1], "draft": True}))' "$version" "$notes" "$body_notes")
release=$(curl -fsS "${auth[@]}" -X POST "$api/releases" -d "$body")
id=$(printf '%s' "$release" | python3 -c 'import json,sys; print(json.load(sys.stdin)["id"])')
upload=$(printf '%s' "$release" | python3 -c 'import json,sys; print(json.load(sys.stdin)["upload_url"].split("{")[0])')
for f in "${files[@]}" ${smaller[@]+"${smaller[@]}"} manifest.json.minisig manifest.json; do
  put "$f" | sed -n 1p
done
curl -fsS "${auth[@]}" -X PATCH "$api/releases/$id" -d '{"draft": false, "make_latest": "true"}' >/dev/null
echo "published: https://github.com/$repo/releases/tag/$version"
# The Downloads table, and the compatibility list with this release in it.
"$here/update-sentient-release-readme.sh"
add_deltas
