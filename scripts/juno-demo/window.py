#!/usr/bin/env python3
"""Look at and act in the app that demo.sh started. Steps run in order:

  window.py shot NAME | key "g h" | type TEXT | click X Y | wheel X Y NOTCHES | wait SECONDS | fit

Places are in logical pixels (1440x900; pictures are twice that). Pictures go to
JUNO_DEMO_HOME/shots. Linux/X11 with xdotool and Pillow.
"""
import os
from pathlib import Path
import subprocess
import sys
import time

from PIL import ImageGrab

HOME = Path(os.environ.get("JUNO_DEMO_HOME", Path.home() / "juno-demo"))
DISPLAY = os.environ.get("JUNO_DEMO_DISPLAY", ":88")
SCALE, WIDTH, HEIGHT = 2, 1440, 900


def xdo(*args):
    return subprocess.run(["xdotool", *args], env=dict(os.environ, DISPLAY=DISPLAY), check=True,
                          timeout=60, capture_output=True, text=True).stdout


def move(x, y):
    xdo("mousemove", str(int(float(x) * SCALE)), str(int(float(y) * SCALE)))
    time.sleep(0.2)


def main():
    args = sys.argv[1:]
    if not args:
        sys.exit(__doc__)
    pid = (HOME / "app.pid").read_text().strip()
    window = xdo("search", "--sync", "--onlyvisible", "--pid", pid).split()[0]
    while args:
        match args:
            case ["fit", *args]:
                xdo("windowmove", window, "0", "0", "windowsize", window, str(WIDTH * SCALE), str(HEIGHT * SCALE),
                    "windowfocus", window)
            case ["shot", name, *args]:
                move(WIDTH - 1, HEIGHT - 1)  # nothing under the pointer
                time.sleep(0.6)
                out = HOME / "shots" / f"{name}.png"
                out.parent.mkdir(parents=True, exist_ok=True)
                ImageGrab.grab(bbox=(0, 0, WIDTH * SCALE, HEIGHT * SCALE), xdisplay=DISPLAY).convert("RGB").save(out)
                print(out)
            case ["key", keys, *args]:
                xdo("key", "--delay", "80", *keys.split())
            case ["type", text, *args]:
                xdo("type", "--delay", "12", text)
            case ["click", x, y, *args]:
                move(x, y)
                xdo("click", "1")
            case ["wheel", x, y, notches, *args]:
                move(x, y)
                xdo("click", "--repeat", str(abs(int(notches))), "--delay", "40", "5" if int(notches) > 0 else "4")
            case ["wait", seconds, *args]:
                time.sleep(float(seconds))
            case _:
                sys.exit(f"not a step: {' '.join(args)}\n\n{__doc__}")
        time.sleep(0.3)


if __name__ == "__main__":
    main()
