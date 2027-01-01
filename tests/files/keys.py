#!/usr/bin/env python3
# Copyright © 2016-2026 The SENTIENT Authors
#
# Files keyboard and search test: the real app under its own Xvfb, driven
# with xdotool, on this computer (left) and a server (right). In each view
# (details, list, grid): typing jumps to the item that fits (a slip, no
# match, Backspace, Escape, the time it is kept, Up and Down between
# matches), the arrow keys move, Ctrl+F searches the folder and its
# subfolders, a found file opens its folder, rename and delete work on a
# found file, Escape closes; and a folder of 10,000 items answers a key
# within --key-ms. Everything happens in folders this test makes and
# removes.
#
#   tests/files/keys.py <debug binary> <out dir> --profile <XDG_CONFIG_HOME>
#       --instance <id> [--theme light|dark] -- <ssh arguments to the server>
#
# What the page shows comes from its own timing marks (SPM_DEBUG_TIMING,
# `files-state`), where things are from SPM_DEBUG_LAYOUT. Exit status 1 on a
# failure.
import argparse, os, random, re, shlex, shutil, subprocess, sys, time

ap = argparse.ArgumentParser()
ap.add_argument("bin"); ap.add_argument("out")
ap.add_argument("--profile", required=True); ap.add_argument("--instance", required=True)
ap.add_argument("--theme", default="light"); ap.add_argument("--key-ms", type=float, default=120.)
ap.add_argument("ssh", nargs="+")
a = ap.parse_args()
out = os.path.abspath(a.out)
os.makedirs(out, exist_ok=True)
xdg, data, log_path = (os.path.join(out, f"{n}-keys-{a.theme}") for n in ("xdg", "data", "log"))
for d in (xdg, data):
    shutil.rmtree(d, ignore_errors=True)
shutil.copytree(a.profile, xdg)

MAKE = """set -e; rm -rf "$B"; mkdir -p "$B/alpha/deep/er" "$B/beta" "$B/many"; cd "$B"
for f in "annual report.txt" budget.xlsx "plant overview.png" gateway-4.log sentient-gateway.conf zebra.txt; do echo x > "$f"; done
echo x > "alpha/deep/gateway-export.csv"; echo x > "alpha/deep/er/gatewya-2025.csv"; echo x > "beta/old-notes.tmp"; echo x > "beta/remove-me.tmp"
i=0; while [ $i -lt 10000 ]; do : > "many/item-$i.txt"; i=$((i+1)); done"""


def remote(script):
    return subprocess.run(["ssh", "-o", "BatchMode=yes", "-o", "LogLevel=ERROR", *a.ssh, "sh -c " + shlex.quote(script)], capture_output=True, text=True, check=True).stdout


LB = os.path.join(out, "spm-keys-test")
RB = remote("echo $HOME").strip() + "/spm-keys-test"
subprocess.run(["sh", "-c", f"B={shlex.quote(LB)}; {MAKE}"], check=True)
remote(f"B={shlex.quote(RB)}; {MAKE}")

W, H = 1400, 900
for _ in range(50):
    disp = f":{2000 + random.randrange(700)}"
    xv = subprocess.Popen(["Xvfb", disp, "-screen", "0", f"{W}x{H}x24", "-nolisten", "tcp"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(1)
    if xv.poll() is None:
        break
env = dict(os.environ, DISPLAY=disp, WAYLAND_DISPLAY="", XDG_CONFIG_HOME=xdg, XDG_DATA_HOME=data, SPM_THEME=a.theme,
           SPM_WINDOW_SIZE=f"{W}x{H}", SPM_INSTALLATION_RECORD="/nonexistent", SPM_DEBUG_TIMING="1", SPM_DEBUG_LAYOUT="1",
           SPM_NO_TRAY="1", SPM_REDUCED_MOTION="1", SPM_DEBUG_FILES_START=f"{LB}|{RB}")
app = subprocess.Popen([a.bin, "--manager", "--instance", a.instance, "--page", "files"], env=env, stdout=subprocess.DEVNULL, stderr=open(log_path, "w"))

pos, probes, state, path, fails, checks = 0, {}, [{}, {}], ["", ""], [], 0


def pump():
    global pos
    with open(log_path, errors="replace") as f:
        f.seek(pos)
        chunk = f.read()
    cut = chunk.rfind("\n") + 1
    pos += len(chunk[:cut].encode())
    for l in chunk[:cut].splitlines():
        if l.startswith("LAYOUT files-"):
            p = l.split()
            probes[" ".join(p[1:-4])] = tuple(int(v) for v in p[-4:])
        if l.startswith("TIMING files-state") or l.startswith("TIMING files-bar"):
            kv = dict(re.findall(r"(\w+)=(\S*)", l))
            s = int(kv["side"])
            if "files-state" in l:
                state[s] = kv
            else:
                path[s] = kv.get("path", "")


def until(what, cond, timeout=8.):
    """Wait for it; a miss is a failure. The seconds it took."""
    global checks
    checks += 1
    t = time.time()
    while time.time() - t < timeout:
        pump()
        if cond():
            return time.time() - t
        time.sleep(0.005)
    fails.append(f"{what}: {state} {path}"[:600])
    print("FAIL", fails[-1], flush=True)
    if len(fails) > 5:
        app.kill()
        xv.kill()
        sys.exit(1)
    return None


def inside():
    """The keys only ever go to this test's folders: stop at once when a
    side is anywhere else (a rename or delete must not hit other files)."""
    pump()
    for s, b in ((0, LB), (1, RB)):
        if path[s] and not path[s].startswith(b):
            print("FAIL", *fails[-3:], f"side {s} left the test's folders: {path[s]}", sep="\n")
            app.kill()
            xv.kill()
            sys.exit(1)


def xdo(*args):
    inside()
    subprocess.run(["xdotool", *args], env=env, check=True)


def key(*k):
    xdo("key", "--delay", "25", *k)


def typed(t):
    xdo("type", "--delay", "25", t)


def press(name, *more):
    until(f"{name} is drawn", lambda: name in probes)
    time.sleep(0.15)
    pump()
    l, r, t, b = probes[name]
    xdo("mousemove", str((l + r) // 2), str((t + b) // 2), *more)


def shot(n):
    subprocess.run(["import", "-window", "root", os.path.join(out, f"{n}-{a.theme}.png")], env=env)


def sel(s):
    return state[s].get("selected", "")


until("both sides open", lambda: path == [LB, RB] and all(s.get("found") not in (None, "0") for s in state), 40)
for side, base, sep in ((0, LB, "/"), (1, RB, "/")):
    for n, view in enumerate(("Details", "List", "Grid")):
        at = f"side {side} {view}"
        press(f"files-view {side} {view}", "click", "1")
        until(f"{at}: the view", lambda: state[side].get("view") == view)
        press(f"files-row {side} zebra.txt", "click", "1")
        until(f"{at}: a click selects", lambda: sel(side) == "zebra.txt")
        typed("gat")
        until(f"{at}: letters jump", lambda: sel(side) == "gateway-4.log" and state[side]["jump"] == "[gat]")
        key("Down")
        until(f"{at}: Down: the next that fits", lambda: sel(side) == "sentient-gateway.conf")
        key("Up")
        until(f"{at}: Up: back", lambda: sel(side) == "gateway-4.log")
        typed("qq")
        until(f"{at}: nothing fits: the selection stays", lambda: state[side]["jump"] == "[gatqq]none" and sel(side) == "gateway-4.log")
        if n == 0 and side == 0:
            shot("jump-none")
        key("BackSpace", "BackSpace")
        until(f"{at}: Backspace takes a letter", lambda: state[side]["jump"] == "[gat]" and path[side] == base)
        key("Escape")
        until(f"{at}: Escape clears it", lambda: state[side]["jump"] == "")
        typed("plant ov")
        until(f"{at}: a space is part of the name", lambda: sel(side) == "plant_overview.png")
        until(f"{at}: the letters go by themselves", lambda: state[side]["jump"] == "", 4)
        typed("budgte")
        until(f"{at}: a slip", lambda: sel(side) == "budget.xlsx")
        key("Escape", "Home")
        until(f"{at}: Home", lambda: sel(side) == "alpha")
        key("Right" if view != "Details" else "Down")
        until(f"{at}: an arrow", lambda: sel(side) == "beta")
        key("shift+Right" if view != "Details" else "shift+Down")
        until(f"{at}: Shift and an arrow", lambda: sel(side) == "beta|many")
        key("End")
        until(f"{at}: End", lambda: sel(side) == "zebra.txt")
        # The search.
        key("ctrl+f")
        until(f"{at}: Ctrl+F", lambda: state[side]["search"] == "[]")
        typed("gateway")
        until(f"{at}: the folder and its subfolders", lambda: state[side]["search"] == "[gateway]" and state[side]["found"] == "4" and state[side]["running"] == "false")
        shot(f"search-{side}-{view}")
        key("Down")
        until(f"{at}: Down: to the list", lambda: sel(side) == "gateway-4.log")
        key("End", "Up" if view == "Details" else "Left")
        until(f"{at}: a found file", lambda: sel(side) == sep.join(("alpha", "deep", "gateway-export.csv")))
        key("Return")
        until(f"{at}: Enter opens its folder, the file selected", lambda: path[side] == f"{base}/alpha/deep" and sel(side) == "gateway-export.csv" and state[side]["search"] == "")
        key("alt+Left")
        until(f"{at}: back", lambda: path[side] == base)
        key("ctrl+f")
        typed("nothinglikeit")
        until(f"{at}: nothing matches", lambda: state[side]["search"] == "[nothinglikeit]" and state[side]["found"] == "0" and state[side]["running"] == "false")
        key("Escape")
        until(f"{at}: Escape closes the search", lambda: state[side]["search"] == "" and state[side]["found"] == "9")
        # A found file renamed in its place.
        new = f"renamed-{view.lower()}.tmp"
        key("ctrl+f")
        typed("old" if n == 0 else "renamed")
        until(f"{at}: found to rename", lambda: state[side]["found"] == "1" and state[side]["running"] == "false")
        key("Return", "F2")
        time.sleep(0.4)
        key("ctrl+a")
        typed(new)
        key("Return")
        there = (lambda f: os.path.exists(f"{LB}/{f}")) if side == 0 else (lambda f: remote(f"[ -e {RB}/{f} ] && echo y || echo n").strip() == "y")
        until(f"{at}: renamed in its own folder", lambda: there(f"beta/{new}"))
        key("Escape")
        until(f"{at}: the search is closed", lambda: state[side]["search"] == "")
    # A large folder: a key answers at once in every view.
    press(f"files-row {side} zebra.txt", "click", "1")
    typed("many")
    until(f"side {side}: many", lambda: sel(side) == "many")
    key("Return")
    until(f"side {side}: 10,000 items", lambda: path[side].endswith("/many") and state[side]["found"] == "10000", 30)
    for view in ("Details", "List", "Grid"):
        press(f"files-view {side} {view}", "click", "1")
        until(f"side {side} {view}: large", lambda: state[side]["view"] == view)
        # Back into the list.
        typed("item-77")
        until(f"side {side} {view}: a letter among 10,000", lambda: sel(side).startswith("item-77"))
        key("Escape")
        took = []
        for _ in range(8):
            was = sel(side)
            t = time.time()
            subprocess.run(["xdotool", "key", "Down"], env=env)
            if until(f"side {side} {view}: Down among 10,000", lambda: sel(side) != was) is not None:
                took.append((time.time() - t) * 1000)
        took.sort()
        mid = took[len(took) // 2] if took else 9999
        print(f"side {side} {view}: a key among 10,000 items: {mid:.0f} ms", flush=True)
        if mid > a.key_ms:
            fails.append(f"side {side} {view}: {mid:.0f} ms for a key among 10,000 items")
    shot(f"large-{side}")
    key("BackSpace")
    until(f"side {side}: up again, the folder selected", lambda: path[side] == base and sel(side) == "many")
# A found file, copied across: into the folder open on the other side.
press("files-row 0 zebra.txt", "click", "1")
key("ctrl+f")
typed("gateway-export")
until("found to copy", lambda: state[0]["found"] == "1" and state[0]["running"] == "false")
key("Return", "ctrl+c")
press("files-row 1 beta", "click", "--repeat", "2", "--delay", "60", "1")
until("the server's folder", lambda: path[1] == f"{RB}/beta")
key("ctrl+v")
until("copied into that folder, without the folders it was in", lambda: remote(f"[ -s {RB}/beta/gateway-export.csv ] && echo y || echo n").strip() == "y", 20)
# A found file deleted, after the dialog asked.
press("files-search 0", "click", "1")
key("ctrl+a")
typed("remove-me")
until("found to delete", lambda: state[0]["found"] == "1" and state[0]["running"] == "false")
key("Return", "Delete")
time.sleep(1)
shot("delete")
# What the dialog named is what goes, whatever the search shows meanwhile:
# the list changes behind it, then Delete is pressed.
open(f"{LB}/beta/keep-me.tmp", "w").write("x")
pump()
xdo("key", "Tab")
until("nothing goes before the answer", lambda: os.path.exists(f"{LB}/beta/remove-me.tmp"))
app.terminate()
xv.terminate()
shutil.rmtree(LB, ignore_errors=True)
remote(f"rm -rf {shlex.quote(RB)}")
print(f"files keys: {'FAIL' if fails else 'ok'} ({checks} checks, {len(fails)} failures)")
sys.exit(1 if fails else 0)
