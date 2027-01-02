"""The real Claude Code in a terminal of its own, without an engine: keys go in, its screen and what its model gets come out.
Needs pyte (/home/user/rev/venv/bin/python3)."""
import fcntl, glob, json, os, pty, re, shutil, signal, struct, subprocess, sys, termios, threading, time
import pyte
sys.path.insert(0, '/home/user/rev/cov/scripts/chat-coverage')
from rig import Rig
HERE = os.path.dirname(os.path.abspath(__file__))
PASTE = lambda t: b'\x1b[200~' + t.encode() + b'\x1b[201~'
KEYS = {'ctrl-u': b'\x15', 'ctrl-k': b'\x0b', 'ctrl-c': b'\x03', 'esc': b'\x1b', 'ctrl-l': b'\x0c', 'ctrl-a': b'\x01', 'ctrl-e': b'\x05', 'ctrl-s': b'\x13', 'up': b'\x1b[A', 'down': b'\x1b[B', 'enter': b'\r', 'ctrl-y': b'\x19', 'bs': b'\x7f', 'ctrl-w': b'\x17', 'ctrl-end': b'\x1b[1;5F', 'ctrl-home': b'\x1b[1;5H'}


class T(Rig):
    def __init__(self, name, cols=120, rows=45, args=()):
        super().__init__('composer-' + name); self.cols, self.rows = cols, rows; self.screen = pyte.Screen(cols, rows); self.stream = pyte.ByteStream(self.screen); self.says = []; self.over = False; self.lock = threading.Lock(); self.raw = b''
        self.fake = subprocess.Popen(['python3', HERE + '/../early/model.py', str(self.model), self.log], stderr=subprocess.DEVNULL); time.sleep(.7)
        self.pid, self.fd = pty.fork()
        if not self.pid:
            env = dict({k: v for k, v in self.env().items() if not k.startswith(('CCR', 'AWS', 'CLOUDSDK', 'GIT_'))}, TERM='xterm-256color', COLORTERM='truecolor'); os.chdir(self.project)
            exe = os.environ.get('TERM_CLAUDE', '/home/user/rev/cli/node_modules/.bin/claude'); os.execve(exe, [exe, '--dangerously-skip-permissions', *args], env)
        fcntl.ioctl(self.fd, termios.TIOCSWINSZ, struct.pack('HHHH', rows, cols, 0, 0)); threading.Thread(target=self.read, daemon=True).start(); threading.Thread(target=self.own, daemon=True).start()
        end = time.time() + 40
        while time.time() < end and not any('❯' in l for l in self.lines()): time.sleep(.2)
        time.sleep(2)
    def read(self):
        while True:
            try: b = os.read(self.fd, 65536)
            except OSError: return
            if not b: return
            with self.lock: self.raw += b; self.stream.feed(b)
            if b'\x1b[c' in b: os.write(self.fd, b'\x1b[?1;2c')
    def own(self):
        last = None
        while not self.over:
            for f in glob.glob(self.home + '/.claude/sessions/*.json'):
                try: v = json.load(open(f))
                except (OSError, ValueError): continue
                if v.get('status') != last: last = v.get('status'); self.says.append((time.time(), last))
            time.sleep(.02)
    def lines(self):
        with self.lock: return [l.rstrip() for l in self.screen.display]
    def composer(self):
        """The lines between the last two rules."""
        ls = self.lines(); r = [i for i, l in enumerate(ls) if l.count('─') > self.cols / 2]
        return [l.replace('\xa0', ' ') for l in ls[r[-2] + 1:r[-1]]] if len(r) > 1 else ['?? ' + repr([l for l in ls if l][-6:])]
    def foot(self): ls = self.lines(); r = [i for i, l in enumerate(ls) if l.count('─') > self.cols / 2]; return [l.strip() for l in ls[r[-1] + 1:] if l.strip()] if r else []
    def key(self, *names, gap=.15):
        for n in names: os.write(self.fd, KEYS.get(n) or n.encode()); time.sleep(gap)
    def paste(self, t, wait=.5): os.write(self.fd, PASTE(t)); time.sleep(wait)
    def send(self, t): self.paste(t); self.key('enter')
    def asked(self):
        """The last user text of each request with tools."""
        out = []
        for l in open(self.log) if os.path.exists(self.log) else []:
            r = json.loads(l)
            if r.get('tools'): out.append([t for role, t in r['turns'] if role == 'user'][-1])
        return out
    def status(self): return self.says[-1][1] if self.says else None
    def wait(self, what, t=20):
        end = time.time() + t
        while time.time() < end:
            if what(): return True
            time.sleep(.05)
        return False
    def turn(self, word='first'): n = len(self.asked()); self.send('SAY said-' + word); self.wait(lambda: len(self.asked()) > n and self.status() == 'idle'); time.sleep(1)
    def show(self, what): print('   %-44s %s | %s | %s' % (what, self.status(), self.composer(), self.foot()[:2]), flush=True)
    def close(self):
        self.over = True
        for p in (self.pid,):
            try: os.kill(p, signal.SIGKILL); os.waitpid(p, 0)
            except OSError: pass
        self.fake.kill()
        if os.path.exists(self.log + '.keys'): print('   keys at the model:', sorted(set(open(self.log + '.keys').read().splitlines())))
