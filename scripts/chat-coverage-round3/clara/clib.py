"""Shared by clara's scripts: Claude sessions whose every word is known, so the
chat, the agent's memory (the model's log) and the files can be compared."""
import sys, re, glob, json, os, time, random, sqlite3, subprocess, uuid, threading
sys.path.insert(0, '/home/user/rev/cov/scripts/chat-coverage')
import rig as rig_module
from agents_lib import *
import pty as ptymod
CLI = CLIS + '/claude'
ASK, SAID = re.compile(r'ask-[a-z0-9]+-\d+x'), re.compile(r'said-[a-z0-9]+-\d+x')


def words(role, text):
    """What the user asked, without the line that says what to answer."""
    return ASK.findall(text) if 'user' in role else SAID.findall(text) if 'assistant' in role else []


BUILD = os.path.basename(BIN)
FAILS = []


def told(path):
    out = []
    for l in open(path):
        try: m = json.loads(l)
        except ValueError: out.append('torn'); continue
        if m.get('type') in ('user', 'assistant') and not m.get('isMeta'):
            c = (m.get('message') or {}).get('content'); out += words(m['type'], c if isinstance(c, str) else '\n'.join(p.get('text') or '' for p in c or [] if isinstance(p, dict)))
    return out


def say_(ok, what, why=''):
    if not ok: FAILS.append(what)
    print('%-4s %s %s' % ('ok' if ok else 'FAIL', what, '' if ok else '| ' + str(why)[:1500]), flush=True)
    return ok


class S:
    """One Claude session, what its chat is to say and what its agent knows."""
    def __init__(self, rig, name, transport, cwd=None, **launch):
        self.rig, self.name, self.transport, self.n = rig, name, transport, 0
        self.chat, self.mem, self.cwd, self.errors, self.clears = [], [], cwd or rig.project, 0, 0
        self.more = launch; self.id = None; self.just_cleared = []

    def prompt(self, lines=()):
        self.n += 1; w = '%s-%02dx' % (self.name, self.n)
        return w, '\n'.join(['ask-' + w, *lines, 'SAY said-' + w])

    def begin(self):
        w, text = self.prompt(); self.id = self.rig.launch('claude', text, transport=self.transport, cwd=self.cwd, **self.more)
        self.got(w); return self

    def got(self, w, wait=40, check=True):
        """The answer came, the chat has it and the agent knew what it should."""
        had = list(self.mem); self.mem += ['ask-' + w, 'said-' + w]; self.chat += ['ask-' + w, 'said-' + w]
        ok = self.rig.has(self.id, 'said-' + w, wait) and self.rig.settled(self.id, 20)
        if not ok: return say_(False, '%s: answer %s' % (self.name, w), [self.rig.row(self.id).get('mode'), self.words()[-6:], self.rig.chat(self.id)[-3:]])
        return self.knew(w, had) if check else True

    def knew(self, w, had):
        sent = [r for r in self.rig.requests() if r['answer'].get('text') == 'said-' + w]
        heard = [x for r, t in sent[-1]['turns'] for x in words(r, t)] if sent else None
        if had is None or None in had: return True
        return heard == had + ['ask-' + w] or say_(False, '%s: memory at %s' % (self.name, w), 'knew %s, should %s' % (heard, had + ['ask-' + w]))

    def turn(self, *lines, **k):
        self.rig.settled(self.id, 20); w, text = self.prompt(lines); self.rig.say(self.id, text); return self.got(w, **k)

    def fail(self):
        self.rig.settled(self.id, 20); n = self.errs(); self.rig.say(self.id, 'FAIL 400'); self.errors += 1
        return say_(bool(until(lambda: self.errs() > n, 20)), self.name + ': the failure shows') and self.rig.settled(self.id, 20)

    def file(self): return os.path.basename(str(self.rig.row(self.id).get('transcript_path')))[:-6]

    def clear(self, wait=True):
        self.rig.settled(self.id, 20); was = self.file(); self.rig.say(self.id, '/clear'); self.clears += 1; before = self.mem
        self.mem = []
        if wait:
            if not until(lambda: self.file() != was, 8): print('  .. %s: the /clear did not come to be' % self.name); self.mem, self.clears = before, self.clears - 1
            time.sleep(0.5); self.rig.settled(self.id, 20)

    def end(self): self.rig.end(self.id); time.sleep(0.5)

    def resume(self, talk=True, **k):
        if talk:
            w, text = self.prompt(); self.rig.launch('claude', text, resume=self.id, transport=self.transport, cwd=self.cwd, **{**self.more, **k}); return self.got(w)
        self.rig.launch('claude', None, resume=self.id, transport=self.transport, cwd=self.cwd, **{**self.more, **k}); self.rig.settled(self.id, 20); time.sleep(1)

    def words(self): return [w for k, t in self.rig.chat(self.id) for w in words(k, str(t))]
    def errs(self): return sum(k == 'error' or 'API Error' in str(t) for k, t in self.rig.chat(self.id))

    def right(self, when):
        """Every word once and in order."""
        until(lambda: self.words() == self.chat, 8)
        now = self.words(); e = self.errs()
        lost = [w for w in self.chat if w not in now]; more = [w for w in now if now.count(w) > 1 or w not in self.chat]
        return say_(now == self.chat and e == self.errors, '%s %s: chat %s' % (self.name, self.transport, when),
                    'lost %s, doubled/foreign %s, errors %d for %d%s' % (lost, sorted(set(more)), e, self.errors, '' if now == self.chat or lost or more else ', ORDER %s' % now))

    def cost(self):
        u = (self.rig.row(self.id).get('usage') or {})
        return {'usd': round(u.get('cost_usd') or 0, 6), 'cache': u.get('cache'), 'ctx': u.get('context_tokens')}


class Hand:
    """A Claude in a terminal that Workspacer did not start."""
    def __init__(self, rig, *args):
        self.rig, self.out = rig, b''
        env = dict(rig.env(), TERM='xterm-256color', COLUMNS='150', LINES='45'); pid, self.fd = ptymod.fork()
        if pid == 0: os.chdir(rig.project); os.execve(CLI, ['claude', '--dangerously-skip-permissions', *args], env)
        self.pid = pid; threading.Thread(target=self.read, daemon=True).start(); time.sleep(4)
    def read(self):
        try:
            while True: self.out += os.read(self.fd, 65536)
        except OSError: pass
    def type(self, text): os.write(self.fd, text.encode()); time.sleep(0.4); os.write(self.fd, b'\r')
    def ask(self, n):
        w = 'hand-%02dx' % n; self.type('ask-' + w + ' \\'); time.sleep(0.3); self.type('SAY said-' + w)
        return bool(until(lambda: any(r['answer'].get('text') == 'said-' + w for r in self.rig.requests()), 15))
    def quit(self):
        try: os.kill(self.pid, 15); time.sleep(1); os.kill(self.pid, 9)
        except OSError: pass


class CRig(AgentsRig):
    def start(self, *a, **k):
        if not self.fake or self.fake.poll() is not None:
            self.fake = subprocess.Popen(['python3', HERE + '/pr3_more_model.py', str(self.model), self.log])
        return super().start(*a, **k)

    def files(self, root=None):
        """{conversation id: its words}"""
        return {os.path.basename(f)[:-6]: told(f) for f in sorted(glob.glob((root or self.home + '/.claude') + '/projects/*/*.jsonl'), key=os.path.getmtime)}

    def rowdb(self, id):
        c = sqlite3.connect('file:%s/data/state.db?mode=ro' % self.root, uri=True); c.row_factory = sqlite3.Row
        cols = [r[1] for r in c.execute('pragma table_info(sessions)')]; want = [x for x in ('transcript_path', 'earlier_transcripts') if x in cols]
        r = c.execute('select %s from sessions where id=?' % ','.join(want), (id,)).fetchone(); c.close(); return dict(r) if r else None

    def drop_chats(self):
        for f in glob.glob(self.root + '/data/chats.db*'): os.remove(f)


def done(rig):
    rig.close(); print('%s: %s' % (os.path.basename(rig.root), 'all held' if not FAILS else '%d FAILED: %s' % (len(FAILS), FAILS)), flush=True)
