# Copyright © 2016-2026 The SENTIENT Authors
"""Clicks through SENTIENT Setup on Windows and films the screen.

setup_windows.py FOLDER: FOLDER holds SENTIENT-Setup-manager-*.exe; the
pictures go to FOLDER\\out.
"""
import glob
import os
import subprocess
import sys
import time

import pyautogui
import win32gui

ROOT = sys.argv[1]
OUT = os.path.join(ROOT, "out")
os.makedirs(OUT, exist_ok=True)
pyautogui.FAILSAFE = False


def shot(name):
    pyautogui.screenshot().save(os.path.join(OUT, name + ".png"))
    print("shot", name, flush=True)


def window():
    found = []
    win32gui.EnumWindows(lambda h, _: found.append(h) if win32gui.IsWindowVisible(h) and win32gui.GetWindowText(h).startswith("SENTIENT") else None, None)
    return found[0] if found else None


def click(x, y, wait=2.0):
    """x, y: from the window's content, right and bottom when negative."""
    h = window()
    left, top = win32gui.ClientToScreen(h, (0, 0))
    _, _, w, he = win32gui.GetClientRect(h)
    pyautogui.click(left + (x if x >= 0 else w + x), top + (y if y >= 0 else he + y))
    time.sleep(wait)


def main():
    shot("00-desktop")
    subprocess.Popen(glob.glob(os.path.join(ROOT, "SENTIENT-Setup-manager-*.exe")))
    for _ in range(60):
        if window():
            break
        time.sleep(1)
    time.sleep(12)
    h = window()
    print("screen", pyautogui.size(), "client", win32gui.ClientToScreen(h, (0, 0)), win32gui.GetClientRect(h), "window", win32gui.GetWindowRect(h), flush=True)
    shot("01-welcome")
    click(257, -84)
    shot("02-accepted")
    click(-55, -29, 12)
    shot("03-check")
    click(-55, -29, 4)
    shot("04-location")
    click(-55, -29, 4)
    shot("05-database")
    for i, y in enumerate((120, 213, 306)):
        click(276, y, 1.5)
        shot(f"06-database-{i}")
    click(-55, -29, 5)
    shot("07-database-settings")
    click(-55, -29, 5)
    shot("08-ports")
    click(-55, -29, 5)
    shot("09-administrator")
    for y, text in ((149, "admin@sentient.local"), (218, "Station-2026!"), (288, "Station-2026!")):
        click(490, y, 0.4)
        pyautogui.write(text, interval=0.03)
    shot("10-administrator-filled")
    for name in ("11-configuration", "12-shortcuts", "13-summary"):
        click(-55, -29, 4)
        shot(name)
    click(-55, -29, 5)
    for i in range(24):
        shot(f"14-install-{i:02d}")
        time.sleep(20)


main()
