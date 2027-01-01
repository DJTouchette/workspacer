"""Drive the real desktop app with stand-in agents. See README.md."""
import csv, io, json, os, shutil, signal, socket, subprocess, sys, time
from pathlib import Path
import websocket
from PIL import ImageGrab, ImageOps, Image
KIT = Path(__file__).resolve().parent
REPO = Path(os.environ.get("WKS_REPO", KIT.parents[3]))
APP = REPO / "apps/native/target/release/wks-native"
SERVER = REPO / "services/hub-rs/target/release/workspacer-rust"
ROOT = Path(os.environ.get("WKS_RUN", "/tmp/wks-sidebar-kit"))
SHOTS = ROOT / "shots"; SHOTS.mkdir(parents=True, exist_ok=True)

def port():
    with socket.socket() as s: s.bind(("127.0.0.1", 0)); return s.getsockname()[1]
def clean_env(home):
    e = {k: v for k, v in os.environ.items() if k in ("PATH", "LANG", "TZ", "LD_LIBRARY_PATH")}
    e.update(HOME=str(home), XDG_CONFIG_HOME=str(home / ".config"), XDG_DATA_HOME=str(home / ".local/share"), XDG_CACHE_HOME=str(home / ".cache"),
             XDG_RUNTIME_DIR=str(home / ".run"), SHELL="/bin/bash", LANG="C.UTF-8", PYTHONDONTWRITEBYTECODE="1")
    for k in ("XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_RUNTIME_DIR"): Path(e[k]).mkdir(parents=True, exist_ok=True)
    os.chmod(e["XDG_RUNTIME_DIR"], 0o700)
    return e
def prepare(name, fresh=True, config=None):
    """A throwaway home with the stand-in as the only `claude`."""
    home = ROOT / name
    if fresh and home.exists(): shutil.rmtree(home)
    home.mkdir(parents=True, exist_ok=True); b = home / "bin"; b.mkdir(exist_ok=True)
    shutil.copy(KIT / "fake_claude.py", b / "claude"); (b / "claude").chmod(0o755)
    env = clean_env(home); env["PATH"] = f"{b}:/usr/local/bin:/usr/bin:/bin"; env["WKS_CLAUDE_BIN"] = str(b / "claude"); env["WKS_NATIVE_KEEP_PATH"] = "1"
    return home, env

class Bus:
    """An owner's connection to a hub."""
    def __init__(self, url, token):
        for i in range(80):
            try: self.ws = websocket.create_connection(url, header=[f"Authorization: Bearer {token}"], timeout=60, suppress_origin=True, http_no_proxy=["127.0.0.1"]); break
            except Exception:
                if i == 79: raise
                time.sleep(.25)
        self.n = 0
    def call(self, method, **params):
        self.n += 1; self.ws.send(json.dumps({"op": "call", "id": str(self.n), "method": method, "params": params}))
        while True:
            f = json.loads(self.ws.recv())
            if str(f.get("id")) == str(self.n) and f.get("op") in ("result", "error"):
                if f["op"] == "error": raise RuntimeError(f"{method}: {f.get('error')}")
                return f.get("result")
    def spawn(self, cwd, message="", label=None, target="", **extra):
        Path(cwd).mkdir(parents=True, exist_ok=True)
        p = dict(cwd=str(cwd), provider="claude", transport="stream", **extra)
        if message: p["message"] = message
        if label: p["label"] = label
        return self.call(target + "launch.spawn", **p)["sessionId"]
    def send(self, sid, text, target=""): return self.call(target + "sessions.sendMessage", sessionId=sid, text=text)
    def rows(self): return self.call("sessions.snapshots")
    def sidebar(self): return self.call("sidebar.get")

class Hub:
    """A standalone backend (`workspacer serve`) in a throwaway home."""
    def __init__(self, name, fresh=True, hub_port=None, config="", peers=None):
        self.home, self.env = prepare(name, fresh); self.name = name
        self.cfg = self.home / ".config/workspacer"; self.cfg.mkdir(parents=True, exist_ok=True)
        if peers: self.env["WORKSPACER_ALLOW_NEW_TOKEN"] = "1"  # the folder already holds peers.json
        if config: (self.cfg / "config.yaml").write_text(config)
        for peer in peers or []:
            (self.cfg / f"{peer['name']}.token").write_text(peer["token"]); os.chmod(self.cfg / f"{peer['name']}.token", 0o600)
        if peers: (self.cfg / "peers.json").write_text(json.dumps([{"name": p["name"], "url": p["url"], "tokenFile": f"{p['name']}.token", "dispatch": True} for p in peers])); os.chmod(self.cfg / "peers.json", 0o600)
        self.port = hub_port or port(); self.start()
    @property
    def url(self): return f"ws://127.0.0.1:{self.port}/bus"
    @property
    def token_file(self): return self.cfg / "remote-token"
    @property
    def token(self): return self.token_file.read_text().strip()
    def start(self):
        self.log = open(self.home / "hub.log", "a")
        self.p = subprocess.Popen([SERVER, "--config-dir", self.cfg, "serve", "--json", "--no-claudemon-init", "--mcp-port", str(port()), "--data-dir", self.home / "data",
            "--claudemon-api-port", str(port()), "--claudemon-hook-port", str(port()), "--hub-port", str(self.port), "--claudemon-db-path", self.home / "sessions.db",
            "--plugins-dir", self.home / "plugins"], env=self.env, stdout=self.log, stderr=self.log, start_new_session=True)
        for _ in range(240):
            if self.p.poll() is not None: raise RuntimeError("hub exited: " + (self.home / "hub.log").read_text()[-2000:])
            if self.token_file.exists():
                try: self.bus = Bus(self.url, self.token); self.bus.call("launch.providers"); return self
                except Exception: pass
            time.sleep(.25)
        raise RuntimeError("hub not ready: " + (self.home / "hub.log").read_text()[-2000:])
    def stop(self, kill=False):
        if self.p.poll() is None:
            os.killpg(self.p.pid, signal.SIGKILL) if kill else self.p.terminate()
            try: self.p.wait(15)
            except subprocess.TimeoutExpired: os.killpg(self.p.pid, signal.SIGKILL); self.p.wait()

class Display:
    def __init__(self, n, w=2800, h=1900):
        self.name = f":{n}"; self.ps = [subprocess.Popen(["Xvfb", self.name, "-screen", "0", f"{w}x{h}x24", "-nolisten", "tcp"], stderr=subprocess.DEVNULL)]; time.sleep(1)
        self.ps.append(subprocess.Popen(["openbox", "--config-file", str(KIT / "ob/rc.xml")], env={**os.environ, "DISPLAY": self.name}, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)); time.sleep(.5)
    def stop(self):
        for p in reversed(self.ps): p.terminate()

class App:
    """The desktop app's window. Either `hub=` (an existing hub) or `local=` (its own embedded backend, in that home)."""
    def __init__(self, display, hub=None, local=None, size=(1280, 820), scale=1, theme="dark", session=None, settings=None, name="app", fresh=True, extra=()):
        self.display = display.name; self.scale = scale; self.size = size
        if hub: self.home, self.env = prepare(f"{hub.name}-{name}", fresh)
        else: self.home, self.env = prepare(local, fresh)
        c = Path(self.env["XDG_CONFIG_HOME"]) / "workspacer"; c.mkdir(exist_ok=True)
        if fresh:
            (c / "native-theme.json").write_text(json.dumps(theme)); (c / "native-settings.json").write_text(json.dumps({"reduce_motion": True, **(settings or {})}))
        self.settings_file = c / "native-settings.json"
        self.env.update(DISPLAY=self.display, GPUI_X11_SCALE_FACTOR=str(scale))
        args = ["--bus", hub.url, "--token-file", hub.token_file] if hub else ["--rust-local-dir", self.home / "store", "--no-claude-hooks"]
        if session: args += ["--session", session]
        self.args = [APP, *args, *extra]; self.start()
    def start(self):
        self.log = open(self.home / "app.log", "a")
        self.p = subprocess.Popen(self.args, env=self.env, stdout=self.log, stderr=self.log, start_new_session=True)
        self.win = self.xdo("search", "--sync", "--onlyvisible", "--pid", str(self.p.pid)).split()[0]
        self.resize(*self.size); time.sleep(3); return self
    def resize(self, w, h):
        self.size = (w, h); self.xdo("windowsize", self.win, str(w * self.scale), str(h * self.scale)); self.xdo("windowmove", self.win, "0", "0"); self.xdo("windowactivate", self.win); time.sleep(.6)
    def windows(self): return self.xdo("search", "--onlyvisible", "--pid", str(self.p.pid)).split()
    def xdo(self, *a, check=True):
        return subprocess.run(["xdotool", *map(str, a)], env={**os.environ, "DISPLAY": self.display}, check=check, timeout=40, capture_output=True, text=True).stdout
    def geometry(self, win=None):
        d = dict(l.split("=") for l in self.xdo("getwindowgeometry", "--shell", win or self.win).splitlines() if "=" in l); return int(d["X"]), int(d["Y"]), int(d["WIDTH"]), int(d["HEIGHT"])
    def image(self, win=None):
        x, y, w, h = self.geometry(win); return ImageGrab.grab(bbox=(max(x, 0), max(y, 0), x + w, y + h), xdisplay=self.display).convert("RGB")
    def shot(self, path, crop=None, win=None):
        """Save the window (crop = logical x0,y0,x1,y1). Returns the path."""
        im = self.image(win)
        if crop: im = im.crop(tuple(int(v * self.scale) for v in crop))
        Path(path).parent.mkdir(parents=True, exist_ok=True); im.save(path); return str(path)
    def sidebar_shot(self, path, width=330): return self.shot(path, (0, 0, width, self.size[1]))
    def move(self, x, y, win=None): self.xdo("mousemove", "--window", win or self.win, int(x * self.scale), int(y * self.scale)); time.sleep(.15)
    def click(self, x, y, button=1, mods=(), double=False, win=None, wait=.5):
        self.move(x, y, win)
        for m in mods: self.xdo("keydown", m)
        self.xdo("click", *(["--repeat", "2", "--delay", "60"] if double else []), button)
        for m in mods: self.xdo("keyup", m)
        time.sleep(wait)
    def rclick(self, x, y, **k): self.click(x, y, button=3, **k)
    def key(self, *keys, wait=.3): self.xdo("key", "--delay", "70", *keys); time.sleep(wait)
    def type(self, text, wait=.4): self.xdo("type", "--delay", "15", text); time.sleep(wait)
    def wheel(self, x, y, notches): self.move(x, y); self.xdo("click", "--repeat", abs(notches), "--delay", "30", "5" if notches > 0 else "4"); time.sleep(.4)
    def drag(self, x, y, x2, y2):
        self.move(x, y); self.xdo("mousedown", "1"); time.sleep(.3)
        for i in range(1, 21): self.move(x + (x2 - x) * i / 20, y + (y2 - y) * i / 20)
        self.xdo("mouseup", "1"); time.sleep(.4)
    def ocr(self, crop=None, win=None):
        """Words on screen: [(text, cx, cy)] in logical pixels, x/y of each line's words."""
        im = self.image(win); ox = oy = 0
        if crop: im = im.crop(tuple(int(v * self.scale) for v in crop)); ox, oy = crop[0], crop[1]
        im = ImageOps.grayscale(im)
        if sum(im.resize((1, 1)).tobytes()) < 128: im = ImageOps.invert(im)
        k = 3 if self.scale == 1 else 1.5; im = im.resize((int(im.width * k), int(im.height * k)), Image.LANCZOS)
        b = io.BytesIO(); im.save(b, "PNG")
        out = subprocess.run(["tesseract", "-", "-", "--psm", "11", "tsv"], input=b.getvalue(), capture_output=True, env={**os.environ, "OMP_THREAD_LIMIT": "1"}).stdout.decode()
        r = []
        for w in csv.DictReader(io.StringIO(out), delimiter="\t", quoting=csv.QUOTE_NONE):
            if (w.get("text") or "").strip(): r.append((w["text"], ox + (int(w["left"]) + int(w["width"]) / 2) / k / self.scale, oy + (int(w["top"]) + int(w["height"]) / 2) / k / self.scale))
        return r
    def find(self, words, crop=None, win=None):
        r = self.ocr(crop, win); want = words.lower().split()
        for i in range(len(r)):
            if i + len(want) <= len(r) and all(want[j] in r[i + j][0].lower() for j in range(len(want))): return r[i][1], r[i][2]
        return None
    def click_text(self, words, crop=None, **k):
        at = self.find(words, crop)
        if not at: raise RuntimeError(f"no {words!r} on screen")
        self.click(*at, **k); return at
    def quit(self, kill=False):
        if self.p.poll() is None:
            if kill: self.p.kill()
            else: self.p.terminate()
            try: self.p.wait(20)
            except subprocess.TimeoutExpired: self.p.kill(); self.p.wait()

def app_bus(app):
    """The hub inside an app started with local=."""
    c = app.home / "store/config"
    for _ in range(80):
        if (c / "hub-port").exists() and (c / "remote-token").exists():
            return Bus(f"ws://127.0.0.1:{(c / 'hub-port').read_text().strip()}/bus", (c / "remote-token").read_text().strip())
        time.sleep(.25)
    raise RuntimeError("the app's hub did not come up")
STATES = [("Answer: pick a colour", "{ask}"), ("Approve: make release", "{approve}"), ("Working: long migration", "{hang}"), ("Failed: model error", "{fail}"),
          ("Sign-in needed", "{signin}"), ("Usage limit hit", "{limit}"), ("Crashed in its turn", "{work 2}{crash}"), ("Finished and unseen", "{say All tests pass now.}"),
          ("Subagent at work", "{subhang Explore the parser}"), ("Stopped by me", "{hang}"), ("Idle and seen", "hello")]
def states(bus, home, settle=5):
    """One session in every state. Returns {label: id}."""
    ids = {}
    for i, (label, prompt) in enumerate(STATES):
        cwd = home / "work" / ["uploader", "billing", "website"][i % 3]; ids[label] = bus.spawn(cwd, prompt, label); time.sleep(.3)
    time.sleep(settle)
    bus.call("sessions.signal", sessionId=ids["Stopped by me"], signal="SIGINT")
    bus.call("sessionSeen.mark", sessionId=ids["Idle and seen"]); time.sleep(1); return ids
