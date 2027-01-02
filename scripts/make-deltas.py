#!/usr/bin/env python3
# Copyright © 2016-2026 The SENTIENT Authors
"""The small downloads of a release: delta updates from the releases before it
(crates/sentient-installer-core/src/delta.rs) and, for SENTIENT, each payload
zstd-compressed. The publish scripts run it before they upload.

  make-deltas.py sentient <version> <folder>
      for each sentient-payload-<system>.tar: <payload>.zst and
      <payload>.from-<v>.delta, listed in <folder>/ways.json, which the
      publish script puts into the manifest
  make-deltas.py manager <version> <folder>
  make-deltas.py gateway <version> <folder>
      for each program and Linux package: <file>.from-<v>.delta

<folder> holds the new release's files. The earlier ones come from
QuakeString/sentient-release and are kept in SENTIENT_DELTA_CACHE (default
~/.cache/sentient-deltas), only those the last run used: about 9 GB for
SENTIENT until every earlier release is there compressed, 2 GB for the Platform
Manager. Work in progress goes there too (up to 3 GB for each delta made).

SENTIENT_DELTA_COUNT: from how many earlier releases (default 5; 0: none).
SENTIENT_DELTA_JOBS:  how many deltas at once (default: what the free memory
                      holds, at most 4; a SENTIENT delta takes about 4 GB).

Every delta is applied to the earlier release's files and must give the new
file, byte for byte, before it counts. One that cannot be made is left out
with a warning: updates from that release then download the whole file. Needs
cargo, zstd and xz.
"""
import concurrent.futures, hashlib, json, os, re, shutil, subprocess, sys, tempfile, urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
REPO = "QuakeString/sentient-release"
PAYLOADS = ["sentient-payload-linux-x86_64.tar", "sentient-payload-linux-aarch64.tar", "sentient-payload-windows-x86_64.tar"]
PRODUCTS = {
    # tag prefix, the program inside its Linux packages
    "sentient": ("", None),
    "manager": ("spm-v", "opt/sentient-platform-manager/sentient-platform-manager"),
    "gateway": ("gateway-", "usr/bin/sentient-gateway"),
}
PACKAGES = (".deb", ".rpm", ".pkg.tar.zst")


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


def fetch(url, to=None):
    headers = {"User-Agent": "sentient-release-tools"}
    if to is None and url.startswith("https://api.github.com/") and os.environ.get("GITHUB_TOKEN"):
        headers["Authorization"] = "Bearer " + os.environ["GITHUB_TOKEN"]
    with urllib.request.urlopen(urllib.request.Request(url, headers=headers), timeout=120) as r:
        if to is None:
            return json.load(r)
        with open(to, "wb") as f:
            shutil.copyfileobj(r, f, 1 << 20)


def number(version):
    return tuple(int(n) for n in version.split("."))


def earlier(prefix, version, count):
    """The newest `count` final releases before `version`: [(version, assets)]."""
    found = {}
    for page in range(1, 11):
        got = fetch(f"https://api.github.com/repos/{REPO}/releases?per_page=100&page={page}")
        for r in got:
            v = r["tag_name"][len(prefix):] if r["tag_name"].startswith(prefix) else ""
            if re.fullmatch(r"\d+(\.\d+)+", v) and not r["draft"] and not r["prerelease"] and number(v) < number(re.split(r"[^\d.]", version)[0]):
                found[v] = {a["name"]: a for a in r["assets"]}
        if len(got) < 100 or len(found) >= count:
            break
    return sorted(found.items(), key=lambda x: number(x[0]), reverse=True)[:count]


class Maker:
    def __init__(self, folder):
        self.folder = folder
        self.cache = os.environ.get("SENTIENT_DELTA_CACHE") or os.path.expanduser("~/.cache/sentient-deltas")
        os.makedirs(self.cache, exist_ok=True)
        self.used = set()
        self.tool = os.environ.get("SIDELTA")
        if not self.tool:
            subprocess.run(["cargo", "build", "--release", "-q", "-p", "sentient-installer-core", "--bin", "sidelta"], cwd=ROOT, check=True)
            target = os.environ.get("CARGO_TARGET_DIR") or os.path.join(ROOT, "target")
            self.tool = os.path.join(target, "release", "sidelta")

    def old(self, asset):
        """The published file `asset`, from the cache or GitHub."""
        digest = (asset.get("digest") or "").removeprefix("sha256:")
        path = os.path.join(self.cache, asset["name"] if digest == "" else f"{digest[:16]}-{asset['name']}")
        self.used.add(os.path.basename(path))
        if not os.path.isfile(path):
            part = tempfile.mktemp(dir=self.cache, prefix=".part-")
            try:
                fetch(asset["browser_download_url"], part)
                if os.path.getsize(part) != asset["size"] or (digest and sha256(part) != digest):
                    raise RuntimeError(f"{asset['name']} did not arrive whole")
                os.replace(part, path)
            finally:
                if os.path.exists(part):
                    os.remove(part)
        return path

    def prune(self, wanted):
        """Drop cached files of releases no later run needs."""
        for n in os.listdir(self.cache):
            if n not in self.used and any(n.endswith(w) or w in n for w in wanted):
                os.remove(os.path.join(self.cache, n))

    def run(self, *args):
        subprocess.run([self.tool, *args], check=True, stdout=subprocess.DEVNULL)

    def check(self, delta, installed, want, work):
        made = os.path.join(work, "made")
        self.run("apply", delta, installed, made)
        if sha256(made) != sha256(want):
            raise RuntimeError("the delta does not give the new file")

    def payload(self, version, asset, packed, new, out):
        with tempfile.TemporaryDirectory(dir=self.cache, prefix=".delta-") as work:
            path = self.old(packed or asset)
            tar = path
            if packed:
                tar = os.path.join(work, "old.tar")
                subprocess.run(["zstd", "-dqf", "--long=31", path, "-o", tar], check=True)
            self.run("payload", version, tar, new, out)
            installed = os.path.join(work, "installed")
            os.mkdir(installed)
            subprocess.run(["tar", "-xf", tar, "-C", installed], check=True)
            self.check(out, installed, new, work)

    def program(self, version, asset, new, out):
        with tempfile.TemporaryDirectory(dir=self.cache, prefix=".delta-") as work:
            self.run("file", version, self.old(asset), new, out)
            self.check(out, self.old(asset), new, work)

    def package(self, version, asset, new, out, inside):
        with tempfile.TemporaryDirectory(dir=self.cache, prefix=".delta-") as work:
            old_program, new_program, plain = (os.path.join(work, n) for n in ("old", "new", "plain"))
            tool = [sys.executable, os.path.join(HERE, "plain-package.py")]
            subprocess.run([*tool, "program", self.old(asset), inside, old_program], check=True)
            subprocess.run([*tool, "program", new, inside, new_program], check=True)
            subprocess.run([*tool, "plain", new, plain], check=True)
            self.run("package", version, old_program, new_program, plain, out)
            self.check(out, old_program, plain, work)


def jobs():
    if os.environ.get("SENTIENT_DELTA_JOBS"):
        return max(1, int(os.environ["SENTIENT_DELTA_JOBS"]))
    try:
        free = next(int(l.split()[1]) for l in open("/proc/meminfo") if l.startswith("MemAvailable")) >> 20
    except (OSError, StopIteration):
        free = 8
    return max(1, min(4, free // 5))


def main():
    if len(sys.argv) != 4 or sys.argv[1] not in PRODUCTS:
        sys.exit(__doc__)
    product, version, folder = sys.argv[1:]
    prefix, inside = PRODUCTS[product]
    count = int(os.environ.get("SENTIENT_DELTA_COUNT") or 5)
    names = sorted(os.listdir(folder))
    ways = {}
    if product == "sentient":
        names = [n for n in PAYLOADS if n in names]
        for n in names:
            out = os.path.join(folder, n + ".zst")
            # Already there: the compressed payload as it was published.
            if not os.path.isfile(out):
                print(f"compressing {n}", flush=True)
                subprocess.run(["zstd", "-19", "--long=27", "-T0", "-qf", os.path.join(folder, n), "-o", out], check=True)
            ways[n] = {"packed": n + ".zst", "deltas": []}
    else:
        programs = ("-linux-x86_64", ".exe") if product == "manager" else ()
        names = [n for n in names if n.endswith(PACKAGES) or (n.startswith("SENTIENT-Setup-manager-") and n.endswith(programs or "\0"))]
    maker = Maker(folder) if count else None
    before = []
    if count:
        try:
            before = earlier(prefix, version, count)
        except OSError as e:
            print(f"warning: the earlier releases could not be listed ({e}): no delta updates", file=sys.stderr)

    def one(n, v, assets):
        new, old_name = os.path.join(folder, n), n.replace(version, v) if product != "sentient" else n
        asset, out = assets.get(old_name), f"{n}.from-{v}.delta"
        if asset is None:
            return None
        path = os.path.join(folder, out)
        try:
            if product == "sentient":
                maker.payload(v, asset, assets.get(n + ".zst"), new, path)
            elif n.endswith(PACKAGES):
                maker.package(v, asset, new, path, inside)
            else:
                maker.program(v, asset, new, path)
        except (OSError, RuntimeError, SystemExit, subprocess.CalledProcessError) as e:
            print(f"warning: no delta update of {n} from {v} ({e})", file=sys.stderr, flush=True)
            if os.path.exists(path):
                os.remove(path)
            return None
        print(f"{out}: {os.path.getsize(path) / 1048576:.1f} MB instead of {os.path.getsize(new) / 1048576:.0f} MB", flush=True)
        return n, v, out

    with concurrent.futures.ThreadPoolExecutor(jobs()) as pool:
        made = list(pool.map(lambda a: one(*a), [(n, v, assets) for n in names for v, assets in before]))
    if maker and before:
        maker.prune(["sentient-payload-"] if product == "sentient" else ["entient-gateway"] if product == "gateway" else ["entient-platform-manager", "SENTIENT-Setup-manager"])
    if product != "sentient":
        return

    def entry(f):
        p = os.path.join(folder, f)
        return {"file": f, "url": f"https://github.com/{REPO}/releases/download/{version}/{f}", "sha256": sha256(p), "size": os.path.getsize(p)}

    for n, w in ways.items():
        w["packed"] = entry(w["packed"])
    for m in made:
        if m:
            ways[m[0]]["deltas"].append({"from": m[1], **entry(m[2])})
    with open(os.path.join(folder, "ways.json"), "w") as f:
        json.dump(ways, f, indent=2)


if __name__ == "__main__":
    main()
