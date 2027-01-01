"""Drives the two desktop clients for real: `wks-tui` in tmux and `wks-native`
under Xvfb with a software Vulkan driver. Both take the binaries from COV_BIN.

    tui = Tui(rig); tui.start()             # a client of the rig's hub
    tui.open('row name'); tui.wait('text')  # what the screen shows
    app = Native(rig); app.start(session=id); app.shot('name'); app.text()
"""
import json, os, re, shutil, signal, subprocess, sys, time
from rig import BIN, PROVIDERS, S, Refused, Rig, free

SHOTS = os.environ.get('COV_SHOTS', S + '/res/apps')
os.makedirs(SHOTS, exist_ok=True)
results = []


def check(name, phase, what, ok, why='', stand_in=False):
    """One result line; `ok` may be a function, or None for not applicable."""
    start = time.time()
    if callable(ok):
        try: ok = ok()
        except Exception as e: ok, why = False, '%s: %s' % (type(e).__name__, e)
    if isinstance(ok, tuple): ok, why = ok
    word = '--' if ok is None else 'ok' if ok else 'FAIL'
    results.append(dict(provider=name, phase=phase, what=what, ok=word, why=str(why)[:900], stand_in=stand_in))
    print('%-4s %-11s %-13s %-38s %s' % (word, name, phase, what, '' if ok else str(why)[:int(os.environ.get("COV_WHY", 200))].replace('\n', ' | ')), flush=True)
    return bool(ok)


def done(rig, script):
    json.dump(results, open('%s/%s.json' % (rig.root, script), 'w'), indent=1)
    print('%s: %d checks, %d failed' % (script, len(results), sum(r['ok'] == 'FAIL' for r in results)))


def until(test, wait=20, every=0.2):
    end = time.time() + wait
    while True:
        got = test()
        if got or time.time() > end: return got
        time.sleep(every)


def up(rig, tries=4):
    """Starts the engine again. `serve` gives up after 20 s when the machine is busy."""
    for left in range(tries - 1, -1, -1):
        try: return rig.start()
        except RuntimeError as e:
            if not left or 'readiness timed out' not in str(e): raise
            print('serve: backend readiness timed out, again', flush=True)
            with open(rig.root + '/serve.log', 'w'): pass


def row(provider): return 'row-%d%d-%s' % ((PROVIDERS.index(provider) + 1,) * 2 + (provider,))  # a fuzzy filter finds one


def named(rig, provider, message, name=None, **more):
    """An agent in a folder of its own name, so that a client's list can be
    searched for it; the hub also names those it started itself."""
    name = name or row(provider)
    more.setdefault('cwd', rig.project + '/' + name); os.makedirs(more['cwd'], exist_ok=True)
    id = rig.launch(provider, message, **more)
    try: rig.bus('sessions.rename', {'sessionId': id, 'name': name, 'title': name})
    except Refused: pass  # no launch record: Pi and OpenCode here
    return id


class Tui:
    def __init__(self, rig, cols=200, rows=60, name='t'):
        self.rig, self.cols, self.rows = rig, cols, rows
        self.sock = '%s/%s.tmux' % (rig.root, name)

    def tmux(self, *args, check=True):
        return subprocess.run(['tmux', '-S', self.sock, *args], capture_output=True, text=True, check=check).stdout

    def start(self, direct=False, args=(), env=None, wait=20):
        rig = self.rig
        where = ['--claudemon-url', 'http://127.0.0.1:%d' % rig.api, '--direct'] if direct else ['--bus', 'ws://127.0.0.1:%d/bus' % rig.port, '--bus-token', rig.token]
        run = [BIN + '/wks-tui', '--no-spawn', *where, *args]
        full = dict(rig.env(), TERM='xterm-256color', LANG='C.UTF-8', LC_ALL='C.UTF-8', **(env or {}))
        subprocess.run(['tmux', '-S', self.sock, '-f', '/dev/null', 'new-session', '-d', '-x', str(self.cols), '-y', str(self.rows), '--', *run], env=full, check=True, cwd=rig.project)
        self.tmux('set', '-g', 'remain-on-exit', 'on'); self.tmux('set', '-sg', 'escape-time', '0')
        self.wait('agents', wait)
        return self

    def screen(self): return self.tmux('capture-pane', '-p')

    def keys(self, *keys, pause=0.15):
        for k in keys:
            self.tmux('send-keys', k); time.sleep(pause)

    def type(self, text, pause=0.15): self.tmux('send-keys', '-l', text); time.sleep(pause)

    def wait(self, text, wait=15):
        want = [text] if isinstance(text, str) else text
        until(lambda: all(w in self.screen() for w in want), wait)
        s = self.screen(); missing = [w for w in want if w not in s]
        return not missing, 'without %s on screen:\n%s' % (missing, trim(s))

    def lacks(self, text):
        s = self.screen(); return text not in s, 'has %s: %s' % (text, trim(s))

    def home(self):
        """Back in the list with nothing open."""
        for _ in range(4): self.keys('Escape', pause=0.1)
        self.keys('/', 'Escape', 'g')  # an Escape while typing the filter clears it

    def open(self, name):
        """Selects the row called `name` with the filter and opens its transcript."""
        self.home(); self.keys('/'); self.type(name, 0.4); self.keys('Enter', 'G', pause=0.3); self.keys('Enter', pause=0.6)
        self.first = self.screen()
        if 't transcript' in self.first.strip().splitlines()[-1]: self.keys('t', pause=0.5)

    def scrollback(self, pages=40):
        """The whole open transcript, scrolled up a page at a time."""
        seen = []
        for _ in range(pages):
            s = self.screen()
            if seen and s == seen[-1]: break
            seen.append(s); self.keys('PageUp', pause=0.12)
        return '\n'.join(reversed(seen))

    def save(self, name): open('%s/%s.txt' % (SHOTS, name), 'w').write(self.screen())

    def close(self): self.tmux('kill-server', check=False)


def trim(screen): return '\n'.join(l.rstrip() for l in screen.splitlines() if l.strip(' │┃╭╮╰╯─'))


class Native:
    """`wks-native` in its own Xvfb with openbox and Mesa's software Vulkan.
    Text is read back from screenshots with tesseract, so say words it can."""

    def __init__(self, rig, width=1250, height=950, name='n'):
        self.rig, self.size, self.tag = rig, (width, height), name
        self.data = '%s/native-%s' % (rig.root, name)
        self.procs, self.proc = [], None

    def start(self, session=None, args=None, settings=None, wait=40):
        rig = self.rig; config = self.data + '/config/workspacer'; os.makedirs(config, exist_ok=True)
        open(config + '/native-theme.json', 'w').write('"light"')
        open(config + '/native-settings.json', 'w').write(json.dumps(dict({'simplified_chat': False}, **(settings or {}))))
        r, w = os.pipe()
        x = subprocess.Popen(['Xvfb', '-displayfd', str(w), '-screen', '0', '%dx%dx24' % self.size, '-nolisten', 'tcp', '-noreset'], pass_fds=[w], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        os.close(w); self.display = ':' + os.fdopen(r).readline().strip(); self.procs = [x]; time.sleep(0.5)
        self.env = dict(rig.env(), DISPLAY=self.display, XDG_CONFIG_HOME=self.data + '/config', XDG_DATA_HOME=self.data + '/data', HUB_TOKEN=rig.token)
        self.procs.append(subprocess.Popen(['openbox'], env=self.env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL))
        self.launch(session, args, wait)
        return self

    def launch(self, session=None, args=None, wait=40):
        run = [BIN + '/wks-native', *(args or ['--bus', 'ws://127.0.0.1:%d/bus' % self.rig.port])] + (['--session', session] if session else [])
        def begin(): self.proc = subprocess.Popen(run, env=self.env, cwd=self.rig.project, stdout=open(self.data + '/app.log', 'a'), stderr=subprocess.STDOUT)
        begin()
        def seen():
            if self.proc.poll() is not None: time.sleep(1); begin()  # a loaded machine's X server may refuse the first try
            out = subprocess.run(['xdotool', 'search', '--onlyvisible', '--pid', str(self.proc.pid)], env=self.env, capture_output=True, text=True).stdout.split()
            return out and out[0]
        self.window = until(seen, wait, 0.5)
        assert self.window, 'no window: ' + open(self.data + '/app.log').read()[-600:]
        self.x('windowfocus', self.window, 'windowmove', self.window, '0', '0', 'windowsize', self.window, str(self.size[0]), str(self.size[1])); time.sleep(2)

    def x(self, *args): subprocess.run(['xdotool', *map(str, args)], env=self.env, check=True, timeout=30)

    def keys(self, *keys, pause=0.4):
        for k in keys: self.x('key', '--delay', '60', *k.split()); time.sleep(pause)

    def type(self, text, pause=0.5): self.x('type', '--delay', '12', text); time.sleep(pause)

    def click(self, x, y, button=1, pause=0.8): self.x('mousemove', x, y, 'click', button); time.sleep(pause)

    def shot(self, name, crop=None):
        """A screenshot in COV_SHOTS; its path."""
        path = '%s/%s.png' % (SHOTS, name)
        subprocess.run(['import', '-display', self.display, '-window', 'root', *(['-crop', crop, '+repage'] if crop else []), path], check=True, capture_output=True, timeout=30)
        return path

    SIDE, CHAT, ALL = (0, 0, 325, 950), (325, 20, 925, 930), (0, 0, 1250, 950)  # parts of the window: x, y, width, height

    def words(self, name=None, area=ALL):
        """[(text, x, y)] of every word in that part of the screen, by tesseract."""
        path = self.shot(name or '.' + self.tag)
        big = path + '.big.png'; subprocess.run(['convert', path, '-crop', '%dx%d+%d+%d' % (area[2:] + area[:2]), '+repage', '-colorspace', 'Gray', '-resize', '200%', big], check=True)
        out = subprocess.run(['tesseract', big, '-', '--psm', '11', 'tsv'], capture_output=True, text=True, env=dict(os.environ, OMP_THREAD_LIMIT='1')).stdout; os.remove(big)
        if not name: os.remove(path)
        rows = [l.split('\t') for l in out.splitlines()[1:]]
        return [(r[11], area[0] + (int(r[6]) + int(r[8]) // 2) // 2, area[1] + (int(r[7]) + int(r[9]) // 2) // 2, r[1:5]) for r in rows if len(r) > 11 and r[11].strip()]

    def lines(self, name=None, area=ALL):
        out, last = [], None
        for t, x, y, where in self.words(name, area):
            if where[:4] == last: out[-1][0] += ' ' + t
            else: out.append([t, x, y])
            last = where[:4]
        return out

    def text(self, name=None, area=ALL): return '\n'.join(l[0] for l in self.lines(name, area))

    def find(self, word, nth=0, area=ALL):
        """Where a line that has `word` starts: (x, y), or None."""
        words = self.words(None, area); hits = [(x, y) for t, x, y, _ in words if word in t]
        if ' ' in word:
            first, rest = word.split(' ', 1)
            hits = [(x, y) for i, (t, x, y, _) in enumerate(words) if first in t and ' '.join(w[0] for w in words[i:i + 9])[len(t) - len(first):].startswith(word)]
        return hits[nth] if len(hits) > abs(nth) - (nth < 0) else None

    def press(self, word, nth=0, button=1, wait=5, area=ALL):
        at = until(lambda: self.find(word, nth, area), wait)
        if not at: raise RuntimeError('no %r on the screen:\n%s' % (word, self.text()))
        self.click(*at, button=button)

    def row(self, name, wait=8):
        """Opens the session called `name` from the sidebar."""
        for _ in range(4):  # rows move as others finish
            self.press(name, wait=wait, area=self.SIDE); self.x('mousemove', self.size[0] - 5, 60); time.sleep(1)
            if name in self.text(None, (325, 20, 925, 65)): break

    def child(self, child):
        """Opens the chat of the subagent whose card has `child`, first in its card
        and then by itself; what each showed, or None without a card."""
        rows = [(x, y) for t, x, y in self.lines(None, self.CHAT) if re.search(child, t)]
        ends = [(x, y) for t, x, y, _ in self.words(None, self.CHAT) if t.strip('.>') in ('Completed', 'Working', 'Finished', 'Failed') for _, at in rows if abs(at - y) < 9]
        if not ends: return None
        self.click(*ends[-1]); time.sleep(1.5); inside = self.text('.' + self.tag + 'child', self.CHAT)
        try: self.press('Open as chat', area=self.CHAT); time.sleep(1.5); return inside, self.text(None, self.CHAT)
        except RuntimeError: return inside, ''

    def quit(self):
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try: self.proc.wait(20)
            except subprocess.TimeoutExpired: self.proc.kill(); self.proc.wait()

    def close(self):
        self.quit()
        for p in reversed(self.procs): p.kill(); p.wait()
