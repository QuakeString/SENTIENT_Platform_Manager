# Copyright © 2016-2026 The SENTIENT Authors
"""Clicks through SENTIENT Setup on Windows and films the screen.

setup_windows.py FOLDER: FOLDER holds SENTIENT-Setup-manager-*.exe; the
pictures, the film and the pointer's track go to FOLDER\\out.
"""
import glob
import os
import subprocess
import sys
import time

import pyautogui

ROOT = sys.argv[1]
OUT = os.path.join(ROOT, "out")
os.makedirs(OUT, exist_ok=True)
pyautogui.FAILSAFE = False


def shot(name):
    pyautogui.screenshot().save(os.path.join(OUT, name + ".png"))
    print("shot", name, flush=True)


def main():
    print("screen", pyautogui.size(), flush=True)
    shot("00-desktop")
    exe = glob.glob(os.path.join(ROOT, "SENTIENT-Setup-manager-*.exe"))[0]
    app = subprocess.Popen([exe])
    for i in (3, 8, 15, 25):
        time.sleep(i if i == 3 else 6)
        shot(f"01-start-{i:02d}")
    print("running", app.poll() is None, flush=True)


main()
