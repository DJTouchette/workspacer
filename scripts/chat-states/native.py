#!/usr/bin/env python3
"""Pictures of the native app in every state (states.mjs), from a running hub.mjs.

  python3 scripts/chat-states/native.py <wks-native> <out dir> [state id...]

WIDTH=640 takes them in a narrow window, without the sidebar.

Linux/X11 with Xvfb, xdotool, tesseract and Pillow. Steps find what to click
by reading the window, so they hold when a layout moves.
"""
import csv
import io
import json
import os
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from PIL import ImageChops, ImageGrab, ImageOps

HERE = Path(__file__).resolve().parent
SCALE = 2
WIDTH = int(os.environ.get("WIDTH", "1180"))
WORKERS = int(os.environ.get("WORKERS", "3"))
CUSTOM = {"active": "review", "themes": [{"id": "review", "name": "Plum", "base": "dark", "corners": "crisp", "colors": {
    "chat": "#17121c", "base": "#120e16", "surface": "#241b2c", "user": "#33243f", "border": "#3a2d47", "selected": "#3f2f4e",
    "accent": "#f0a6ca", "primary": "#d67ab1", "text": "#f3eaf7", "prose": "#ddd0e4", "muted": "#a896b3"}}]}


class Window:
    def __init__(self, display, binary, state):
        native = state.get("native") or {}
        self.display, self.size = display, (native.get("width", WIDTH), native.get("height", 820))
        # The narrow window has no sidebar; the rest of it starts past this.
        self.left = (320 if self.size[0] >= 900 else 0) * SCALE
        self.home = tempfile.TemporaryDirectory(prefix="wks-chat-states-")
        config = Path(self.home.name) / "workspacer"
        config.mkdir()
        theme = state.get("theme", "dark")
        (config / "native-theme.json").write_text(json.dumps("dark" if theme == "custom" else theme))
        if theme == "custom":
            (config / "native-custom-themes.json").write_text(json.dumps(CUSTOM))
        (config / "native-settings.json").write_text(json.dumps({
            "simplified_chat": state.get("simple", True), "text_size": state.get("text", 15), "reduce_motion": True}))
        env = dict(os.environ, DISPLAY=display, XDG_CONFIG_HOME=self.home.name, HOME=self.home.name,
                   GPUI_X11_SCALE_FACTOR=str(SCALE))
        port = os.environ.get("PORT", "7799")
        self.process = subprocess.Popen([binary, "--bus", f"ws://127.0.0.1:{port}/bus/{state['id']}", "--session", state["id"]],
                                        env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        self.id = self.xdo("search", "--sync", "--onlyvisible", "--pid", str(self.process.pid)).split()[0]
        self.xdo("windowmove", self.id, "0", "0", "windowsize", self.id, *(str(v * SCALE) for v in self.size), "windowfocus", self.id)

    def xdo(self, *args):
        return subprocess.run(["xdotool", *args], env=dict(os.environ, DISPLAY=self.display), check=True, timeout=25,
                              capture_output=True, text=True).stdout

    def shot(self):
        return ImageGrab.grab(bbox=(0, 0, *(v * SCALE for v in self.size)), xdisplay=self.display).convert("RGB")

    def move(self, x, y):
        self.xdo("mousemove", "--window", self.id, str(int(x)), str(int(y)))

    def find(self, words):
        """Where a word (or the first of several) is on screen, right of the sidebar."""
        image = ImageOps.grayscale(self.shot())
        if sum(image.resize((1, 1)).tobytes()) < 128:
            image = ImageOps.invert(image)
        data = io.BytesIO()
        image.save(data, "PNG")
        tsv = subprocess.run(["tesseract", "-", "-", "--psm", "11", "tsv"], input=data.getvalue(), capture_output=True,
                             check=True, env=dict(os.environ, OMP_THREAD_LIMIT="1")).stdout.decode()
        rows = [r for r in csv.DictReader(io.StringIO(tsv), delimiter="\t", quoting=csv.QUOTE_NONE) if r["text"].strip()]
        want = words.split()
        for i, row in enumerate(rows):
            if int(row["left"]) > self.left and all(i + n < len(rows) and w.lower() in rows[i + n]["text"].lower() for n, w in enumerate(want)):
                return int(row["left"]) + int(row["width"]) / 2, int(row["top"]) + int(row["height"]) / 2
        raise RuntimeError(f"no “{words}” on screen")

    def close(self):
        self.process.terminate()
        try:
            self.process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        self.home.cleanup()


def capture(display, binary, state, out):
    steps = state.get("native") or {}
    window = Window(display, binary, state)
    try:
        time.sleep(steps.get("settle", 3))
        away = window.size[0] * SCALE - 2, 2
        for words in steps.get("click", []):
            window.move(*window.find(words))
            window.xdo("click", "1")
            window.move(*away)
            time.sleep(0.8)
        if "send" in steps:
            window.xdo("key", "ctrl+l")
            window.xdo("type", steps["send"])
            window.xdo("key", "ctrl+Return")
            time.sleep(1.2)
        if steps.get("top"):
            window.move(window.size[0] * SCALE * 0.65, window.size[1] * SCALE / 2)
            window.xdo("click", "--repeat", "400", "--delay", "3", "4")
            time.sleep(1.2)
        if "hover" in steps:
            window.move(*window.find(steps["hover"]))
            time.sleep(0.6)
        if "react" in steps:
            # The React button is the leftmost thing that shows once the pointer is on the reply.
            before = window.shot()
            window.move(*window.find(steps["react"]))
            time.sleep(0.6)
            left = window.left + 20 * SCALE
            box = ImageChops.difference(before, window.shot()).crop((left, 0, *before.size)).getbbox()
            window.move(left + box[0] + 8 * SCALE, (box[1] + box[3]) / 2)
            time.sleep(0.3)
            window.xdo("click", "1")
            window.move(*away)
            time.sleep(0.6)
        window.shot().save(out / f"{state['id']}.png")
    finally:
        window.close()


def main():
    binary, out, *ids = sys.argv[1:]
    out = Path(out)
    out.mkdir(parents=True, exist_ok=True)
    states = json.loads(subprocess.check_output(
        ["node", "--input-type=module", "-e", f"import {{ STATES }} from '{HERE}/states.mjs'; console.log(JSON.stringify(STATES.map(({{ items, ...s }}) => s)))"]))
    states = [s for s in states if s.get("native") is not False and (not ids or s["id"] in ids)]
    failed = []

    def worker(n):
        display = f":{70 + n}"
        server = subprocess.Popen(["Xvfb", display, "-screen", "0", "3400x2400x24", "-nolisten", "tcp"], stderr=subprocess.DEVNULL)
        time.sleep(0.8)
        try:
            for state in states[n::WORKERS]:
                try:
                    capture(display, str(Path(binary).resolve()), state, out)
                except Exception as error:  # one state must not stop the rest
                    failed.append(state["id"])
                    print(state["id"], error, file=sys.stderr)
        finally:
            server.terminate()

    with ThreadPoolExecutor(WORKERS) as pool:
        list(pool.map(worker, range(WORKERS)))
    sys.exit(bool(failed))


if __name__ == "__main__":
    main()
