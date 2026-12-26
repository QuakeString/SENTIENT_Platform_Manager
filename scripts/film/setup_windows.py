# Copyright © 2016-2026 The SENTIENT Authors
"""Clicks through SENTIENT Setup on Windows and films the screen.

setup_windows.py FOLDER: FOLDER holds SENTIENT-Setup-manager-*.exe; the film
goes to FOLDER\\out: per part a folder of pictures (named by their time) and
log.json with the pointer's track, the clicks and the start of every spoken
line. The pointer is not in the pictures, the cutting tool draws it. How long
each line is spoken comes from timing.json beside this file.
"""
import ctypes
import glob
import json
import os
import shutil
import subprocess
import sys
import threading
import time
import tkinter
import urllib.request

ctypes.windll.shcore.SetProcessDpiAwareness(2)

import imageio_ffmpeg
import pyautogui
import win32api
import win32con
import win32gui

ROOT = sys.argv[1]
OUT = os.path.join(ROOT, "out")
HERE = os.path.dirname(os.path.abspath(__file__))
TIMING = json.load(open(os.path.join(HERE, "timing.json")))
LINE, PIECE = TIMING["lines"], TIMING["pieces"]
NEXT = (1045, 731)
os.makedirs(OUT, exist_ok=True)
pyautogui.FAILSAFE = False
pyautogui.PAUSE = 0


def shot(name):
    image = pyautogui.screenshot()
    image.save(os.path.join(OUT, name + ".png"))
    print("shot", name, flush=True)
    return image


# ---- the desktop -----------------------------------------------------------

class Luid(ctypes.Structure):
    _fields_ = [("low", ctypes.c_uint32), ("high", ctypes.c_int32)]


class DpiGet(ctypes.Structure):
    _fields_ = [("type", ctypes.c_int32), ("size", ctypes.c_uint32), ("adapter", Luid), ("id", ctypes.c_uint32),
                ("lowest", ctypes.c_int32), ("current", ctypes.c_int32), ("highest", ctypes.c_int32)]


class DpiSet(ctypes.Structure):
    _fields_ = [("type", ctypes.c_int32), ("size", ctypes.c_uint32), ("adapter", Luid), ("id", ctypes.c_uint32),
                ("step", ctypes.c_int32)]


def scale_125():
    """Display scale 125 %, as Settings sets it (without signing out)."""
    user = ctypes.windll.user32
    paths, modes = ctypes.c_uint32(), ctypes.c_uint32()
    user.GetDisplayConfigBufferSizes(2, ctypes.byref(paths), ctypes.byref(modes))
    path = (ctypes.c_ubyte * (72 * paths.value))()
    mode = (ctypes.c_ubyte * (64 * modes.value))()
    r = user.QueryDisplayConfig(2, ctypes.byref(paths), path, ctypes.byref(modes), mode, None)
    adapter, source = Luid.from_buffer_copy(bytes(path)[:8]), int.from_bytes(bytes(path)[8:12], "little")
    get = DpiGet(-3, ctypes.sizeof(DpiGet), adapter, source)
    g = user.DisplayConfigGetDeviceInfo(ctypes.byref(get))
    put = DpiSet(-4, ctypes.sizeof(DpiSet), adapter, source, get.lowest + 1)
    s = user.DisplayConfigSetDeviceInfo(ctypes.byref(put))
    print("scale: query", r, "get", g, get.lowest, get.current, get.highest, "set", s, flush=True)
    time.sleep(4)


def windows():
    found = []
    win32gui.EnumWindows(lambda h, _: found.append((h, win32gui.GetWindowText(h), win32gui.GetClassName(h))) if win32gui.IsWindowVisible(h) else None, None)
    return found


def backdrop():
    """A plain picture over the desktop's icons, above the taskbar."""
    def run():
        t = tkinter.Tk()
        t.overrideredirect(True)
        w, h = win32api.GetSystemMetrics(0), win32api.GetSystemMetrics(1)
        bar = win32gui.GetWindowRect(win32gui.FindWindow("Shell_TrayWnd", None))
        t.geometry(f"{w}x{bar[1]}+0+0")
        c = tkinter.Canvas(t, highlightthickness=0)
        c.pack(fill="both", expand=True)
        for y in range(bar[1]):
            k = y / h
            c.create_line(0, y, w, y, fill="#%02x%02x%02x" % tuple(round(a + (b - a) * k) for a, b in ((120, 70), (170, 135), (178, 138))))
        t.lower()
        t.mainloop()
    threading.Thread(target=run, daemon=True).start()
    time.sleep(3)


def find(title):
    return next((h for h, t, _ in windows() if t.startswith(title)), None)


# ---- the recorder ----------------------------------------------------------

class Recorder:
    def __init__(self):
        self.recording = False
        self.x, self.y = 960, 560
        win32api.SetCursorPos((self.x, self.y))

    def use(self, h):
        """The window the coordinates count from, at one place and size."""
        self.scale = ctypes.windll.user32.GetDpiForWindow(h) / 96
        w, he = round(1100 * self.scale), round(760 * self.scale)
        left, top = (1920 - w) // 2, max(8, (1080 - round(40 * self.scale) - he) // 2)
        win32gui.SetWindowPos(h, win32con.HWND_TOP, left, top, w, he, win32con.SWP_SHOWWINDOW)
        try:
            win32gui.SetForegroundWindow(h)
        except Exception as e:
            print("foreground", e, flush=True)
        time.sleep(1)
        self.left, self.top = win32gui.ClientToScreen(h, (0, 0))
        print("window", win32gui.GetWindowText(h), "scale", self.scale, "content at", self.left, self.top, win32gui.GetClientRect(h), flush=True)

    def log(self, down):
        if self.recording:
            self.track.append([time.time(), self.x * .75, self.y * .75, down])

    def start(self, name):
        self.folder = os.path.join(OUT, name)
        shutil.rmtree(self.folder, ignore_errors=True)
        os.mkdir(self.folder)
        self.name, self.track, self.marks, self.recording = name, [], [], True
        self.ffmpeg = subprocess.Popen(
            [imageio_ffmpeg.get_ffmpeg_exe(), "-v", "error", "-f", "gdigrab", "-draw_mouse", "0", "-framerate", "30", "-i", "desktop", "-copyts", "-vsync", "passthrough",
             "-vf", "mpdecimate=hi=64:lo=64:frac=0:max=30", "-q:v", "2", "-f", "image2", "-enc_time_base", "1/1000", "-frame_pts", "1", os.path.join(self.folder, "f%d.jpg")],
            stdin=subprocess.PIPE)
        t = time.time()
        while not glob.glob(os.path.join(self.folder, "f*.jpg")) and time.time() - t < 15:
            time.sleep(.05)
        self.t0 = time.time()
        self.log(0)
        time.sleep(.3)

    def stop(self):
        time.sleep(.4)
        t1 = time.time()
        self.ffmpeg.stdin.write(b"q")
        self.ffmpeg.stdin.flush()
        self.ffmpeg.wait()
        self.recording = False
        wrap = 2 ** 32
        when = lambda v: (v + round((self.t0 * 1000 - v) / wrap) * wrap) / 1000
        frames = sorted([when(int(f[1:-4])), f] for f in os.listdir(self.folder) if f.endswith(".jpg"))
        json.dump(dict(t0=self.t0, t1=t1, frames=frames, cur=self.track, zooms=[], marks=self.marks), open(os.path.join(self.folder, "log.json"), "w"))
        print(self.name, len(frames), "frames", round(t1 - self.t0, 1), "s", flush=True)

    def line(self, n, act, gap=.55):
        t = time.time()
        self.n, self.piece, self.spoken, self.began = n, 0, 0, t
        self.marks.append([n, t])
        act()
        time.sleep(max(0, t + LINE[n - 1] + gap - time.time(), self.spoken + gap - .1 - time.time()))
        print("line", n, LINE[n - 1], round(time.time() - t, 1), flush=True)

    def say(self):
        time.sleep(max(0, self.spoken + .06 - time.time()))
        t = time.time()
        self.marks.append([f"{self.n}_{self.piece}", t])
        self.spoken = t + PIECE[str(self.n)][self.piece]
        self.piece += 1

    def at(self, second):
        time.sleep(max(0, self.began + second - time.time()))

    def move(self, x, y, ms=700):
        x, y = self.left + self.scale * x, self.top + self.scale * y
        x0, y0, t0 = self.x, self.y, time.time()
        ms = max(250, min(ms, 200 + ((x - x0) ** 2 + (y - y0) ** 2) ** .5))
        k = 0
        while k < 1:
            k = min(1, (time.time() - t0) * 1000 / ms)
            e = 4 * k ** 3 if k < .5 else 1 - (-2 * k + 2) ** 3 / 2
            self.x, self.y = x0 + (x - x0) * e, y0 + (y - y0) * e
            win32api.SetCursorPos((int(self.x), int(self.y)))
            self.log(0)
            time.sleep(.01)

    def click(self, x, y, ms=700):
        self.move(x, y, ms)
        time.sleep(.14)
        self.log(1)
        win32api.mouse_event(win32con.MOUSEEVENTF_LEFTDOWN, 0, 0)
        time.sleep(.07)
        win32api.mouse_event(win32con.MOUSEEVENTF_LEFTUP, 0, 0)
        time.sleep(.06)

    def type(self, text):
        pyautogui.write(text, interval=.055)


# ---- the parts -------------------------------------------------------------

def setup(r):
    r.start("A")

    def welcome():
        r.say(); r.move(110, 280, 900); r.move(110, 520, 900)
        r.say(); r.move(500, 560, 600); r.click(257, 676); time.sleep(.4)
        r.say(); r.click(*NEXT)

    def check():
        r.say(); r.move(620, 420)
        r.say(); r.move(430, 130); r.at(3.9); r.move(760, 130)
        r.say(); r.click(277, 121)
        r.say(); r.move(560, 300)

    def ready():
        r.say(); r.move(294, 300); r.move(294, 510, 1200)
        r.say(); r.move(480, 434, 700); r.move(690, 434, 900)

    def database():
        time.sleep(.3)
        r.say(); r.move(560, 230); r.click(*NEXT); time.sleep(.3)
        r.say(); r.move(560, 150)
        r.say(); r.click(277, 120)
        r.say(); time.sleep(.3); r.move(420, 305)
        r.say(); r.move(560, 318)
        r.say(); r.move(700, 480)

    def ports():
        time.sleep(.3)
        r.say(); r.move(400, 280, 600)
        r.say(); r.click(*NEXT); time.sleep(.3)
        r.say(); r.move(500, 125)
        r.say(); r.move(500, 163)

    def administrator():
        time.sleep(.3)
        r.say(); r.move(560, 110)
        r.say(); r.click(490, 149); r.type("admin@sentient.local")
        r.say(); r.click(490, 218); r.type("Station-2026!"); r.click(490, 288, 400); r.type("Station-2026!")
        r.say(); r.move(700, 480)

    def summary():
        time.sleep(.3)
        r.say(); r.move(500, 200)
        r.say(); r.click(*NEXT); r.move(420, 112, 600); time.sleep(.3); r.click(*NEXT); time.sleep(.2)
        r.say(); r.move(560, 140); r.move(560, 390, 1600); shot("summary")
        r.say(); r.click(*NEXT)

    r.line(3, welcome)
    r.line(4, check)
    r.line(5, ready); r.click(*NEXT)
    r.line(6, database); r.click(*NEXT)
    r.line(7, ports); r.click(*NEXT)
    r.line(8, administrator); r.click(*NEXT)
    r.line(9, summary)
    r.line(10, lambda: (r.at(1), r.move(620, 260), r.at(4), r.move(620, 600)))
    r.stop()


def finish(r):
    r.start("B")
    r.line(11, lambda: (r.say(), r.move(330, 130), r.say(), r.move(560, 178), r.say(), r.move(560, 208), r.say(), r.click(465, 375), time.sleep(.3)), gap=.3)
    r.stop()


def manager(r):
    r.start("C")
    r.line(12, lambda: (r.say(), r.move(400, 182), r.say(), r.move(760, 216), r.move(760, 280, 500), r.say(), r.move(95, 228, 900), r.say(), r.move(140, 316, 500)))
    time.sleep(.5)
    r.stop()
    r.start("E")
    r.line(1, lambda: (r.at(2.2), r.move(400, 182, 1200), r.at(4.6), r.move(500, 253, 900), r.at(6.4), r.move(120, 60, 1200)))
    time.sleep(1.5)
    r.stop()


def installed(h):
    """Waits until SENTIENT answers and the window stands still."""
    end, up = time.time() + 1200, False
    still, last, n = 0, None, 0
    while time.time() < end and still < 6:
        time.sleep(2)
        n += 1
        if not up:
            try:
                up = urllib.request.urlopen("http://127.0.0.1:8080/", timeout=3).status == 200
            except Exception:
                pass
        now = pyautogui.screenshot(region=(*win32gui.ClientToScreen(h, (0, 0)), *win32gui.GetClientRect(h)[2:])).tobytes()
        still = still + 1 if now == last and (up or n > 150) else 0
        last = now
        if n % 15 == 1:
            shot(f"install-{n:03d}")
    print("installed", up, "after", n * 2, "s", flush=True)


def main():
    clean = {k: v for k, v in os.environ.items() if k.upper() != "PSMODULEPATH"}
    probe = ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command", "$null = ConvertTo-SecureString 'x' -AsPlainText -Force; if ($?) { 'works' }"]
    for name, env in (("PSModulePath of PowerShell 7", None), ("without PSModulePath", clean)):
        o = subprocess.run(probe, env=env, capture_output=True, text=True)
        print("secure string,", name + ":", (o.stdout + o.stderr).strip()[:300], flush=True)
    scale_125()
    for h, title, kind in windows():
        if kind not in ("Progman", "WorkerW", "Shell_TrayWnd"):
            print("hide", title, kind, flush=True)
            win32gui.ShowWindow(h, win32con.SW_HIDE)
    backdrop()
    subprocess.Popen(glob.glob(os.path.join(ROOT, "SENTIENT-Setup-manager-*.exe")), env=clean)
    for _ in range(60):
        if find("SENTIENT"):
            break
        time.sleep(1)
    time.sleep(12)
    h = find("SENTIENT")
    r = Recorder()
    r.use(h)
    shot("welcome")
    setup(r)
    installed(h)
    shot("finish")
    finish(r)
    time.sleep(20)
    print("windows", windows(), flush=True)
    shot("manager-0")
    m = find("SENTIENT Platform Manager")
    if find("SENTIENT Setup"):
        win32gui.ShowWindow(find("SENTIENT Setup"), win32con.SW_HIDE)
    if m:
        r.use(m)
        time.sleep(15)
        shot("manager")
        manager(r)


main()
