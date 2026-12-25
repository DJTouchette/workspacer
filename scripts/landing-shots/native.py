#!/usr/bin/env python3
"""The website's pictures of the desktop app, from a running hub.mjs.

  python3 scripts/landing-shots/native.py <wks-native> <out dir> [name...]

Linux/X11 with Xvfb, xdotool and Pillow. The window, its throwaway home folder
and the screen grab are scripts/chat-states/native.py's; what is here is which
pictures to take. PORT is the hub's, WORKERS how many windows run at once.

A shot's steps, in order:
  "g j"          keys, typed with no pause: a chord is dropped after a second
  ("type", s)    text, into whatever has the focus
  ("click", x, y)  a click, in logical pixels
  ("drag", x, y, to)  a drag sideways, from x to another x
  ("wheel", x, y, n)  the wheel, n notches down (up when negative)
"""
from concurrent.futures import ThreadPoolExecutor
import os
from pathlib import Path
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "chat-states"))
from native import SCALE, Window  # noqa: E402

WIDE, PAGE = (1280, 800), (1000, 680)
#        name                  session     theme    size   steps
SHOTS = [
    ("app-dark", "s-upload", "dark", WIDE, []),
    ("app-light", "s-upload", "light", WIDE, []),
    ("native-spawn", "s-upload", "dark", WIDE, [("wheel", 800, 400, -4), ("wheel", 800, 400, -4), ("click", 392, 180), ("wheel", 800, 400, -30), ("wheel", 800, 400, 3)]),
    ("native-wake", "s-upload", "dark", WIDE, [("click", 430, 198)]),
    ("native-pr", "s-search", "dark", WIDE, [("wheel", 800, 400, -1)]),
    ("native-changes", "s-upload", "dark", WIDE, ["g d"]),
    ("native-changes-light", "s-upload", "light", WIDE, ["g d"]),
    ("native-triage", "juno", "dark", WIDE, [("drag", 307, 400, 352)]),
    ("native-triage-light", "juno", "light", WIDE, [("drag", 307, 400, 352)]),
    ("native-tickets", "s-upload", "dark", WIDE, ["g i", ("click", 620, 206)]),
    ("native-tickets-light", "s-upload", "light", WIDE, ["g i", ("click", 620, 206)]),
    ("native-questions", "s-billing", "dark", PAGE, []),
    ("native-new-agent", "s-billing", "dark", PAGE, ["ctrl+n", ("type", "Add a search box to the invoices page. Write a test first."), ("click", 945, 348)]),
    ("native-jobs", "s-upload", "dark", PAGE, ["g j"]),
    ("native-history", "s-upload", "dark", PAGE, ["g h"]),
    ("native-projects", "s-upload", "dark", PAGE, ["g p"]),
    ("native-settings", "s-upload", "dark", PAGE, ["g s"]),
    ("native-remote", "s-upload", "dark", PAGE, ["g s", ("click", 355, 547), ("wheel", 680, 500, 4), ("click", 680, 496)]),
    ("native-terminal", "s-upload", "dark", PAGE, ["g t"]),
]


def capture(display, binary, shot, out):
    name, session, theme, (width, height), steps = shot
    window = Window(display, binary, {"id": session, "theme": theme, "native": {"width": width, "height": height}})
    away = str(width * SCALE - 2), str(height * SCALE - 2)

    def point(x, y):
        window.move(x * SCALE, y * SCALE)
        time.sleep(0.2)
    try:
        time.sleep(5)
        for step in steps:
            match step:
                case str():
                    # Out of the composer first: it takes letters as text.
                    window.xdo("key", "--delay", "80", *(["Escape"] if "+" not in step else []), *step.split())
                case ("type", text):
                    window.xdo("type", "--delay", "15", text)
                case ("click", x, y):
                    point(x, y)
                    window.xdo("click", "1")
                case ("wheel", x, y, notches):
                    point(x, y)
                    window.xdo("click", "--repeat", str(abs(notches)), "--delay", "40", "5" if notches > 0 else "4")
                case ("drag", x, y, to):
                    point(x, y)
                    window.xdo("mousedown", "1")
                    time.sleep(0.5)  # the window follows the pointer from its next frame on
                    for at in range(x, to, 5):
                        window.move(at * SCALE, y * SCALE)
                        time.sleep(0.05)
                    window.move(to * SCALE, y * SCALE)
                    window.xdo("mouseup", "1")
            window.move(*away)
            time.sleep(1.5)
        time.sleep(1)
        window.shot().save(out / f"{name}.png")
        print("captured", name)
    finally:
        window.close()


def main():
    binary, out, *names = sys.argv[1:]
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    shots = [shot for shot in SHOTS if not names or shot[0] in names]
    if missing := set(names) - {shot[0] for shot in shots}:
        sys.exit(f"no such picture: {', '.join(sorted(missing))}")
    workers = min(int(os.environ.get("WORKERS", "3")), len(shots))
    failed = []

    def worker(n):
        display = f":{90 + n}"
        server = subprocess.Popen(["Xvfb", display, "-screen", "0", "2560x1600x24", "-nolisten", "tcp"], stderr=subprocess.DEVNULL)
        time.sleep(1)
        try:
            for shot in shots[n::workers]:
                try:
                    capture(display, str(Path(binary).resolve()), shot, out)
                except Exception as error:  # one picture must not stop the rest
                    failed.append(shot[0])
                    print(shot[0], error, file=sys.stderr)
        finally:
            server.terminate()

    with ThreadPoolExecutor(workers) as pool:
        list(pool.map(worker, range(workers)))
    sys.exit(bool(failed))


if __name__ == "__main__":
    main()
