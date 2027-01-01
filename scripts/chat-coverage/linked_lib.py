"""Two real installs on this computer, linked to each other as the product
links them: each owner runs `workspacer token create`, puts the token in a
file and calls `federation.addPeer`; `token bind-peer` names the other side."""
import base64, json, os, subprocess, sys, threading, time
from rig import *
from websockets.sync.client import connect as ws_connect

SAVED = ['copilot', 'opencode', 'pi', 'antigravity', 'acp']


class Checks:
    def __init__(self, name): self.name, self.rows = name, []

    def __call__(self, what, run, provider='', phase=''):
        start = time.time()
        try:
            said = run()
            ok, why = said if isinstance(said, tuple) else (bool(said), '' if said else 'false')
        except Exception as e: ok, why = False, '%s: %s' % (type(e).__name__, e)
        why = why if isinstance(why, str) else json.dumps(why, ensure_ascii=False)
        self.rows.append(dict(provider=provider, phase=phase, what=what, ok=bool(ok), why=why[:3000], s=round(time.time() - start, 1)))
        print('%-4s %-11s %-16s %-44s %s' % ('ok' if ok else 'FAIL', provider, phase, what, '' if ok else why[:500].replace('\n', ' ')), flush=True)
        return bool(ok)

    def note(self, what, value, provider='', phase=''):
        value = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False)
        self.rows.append(dict(provider=provider, phase=phase, what=what, ok=None, why=value[:6000]))
        print('note %-11s %-16s %-44s %s' % (provider, phase, what, value[:900].replace('\n', ' ')), flush=True)

    def save(self):
        path = '%s/linked-%s.json' % (ROOTS, self.name)
        json.dump(self.rows, open(path, 'w'), indent=1)
        bad = [r for r in self.rows if r['ok'] is False]
        print('%s: %d checks, %d failed -> %s' % (self.name, len([r for r in self.rows if r['ok'] is not None]), len(bad), path))


def holds(value, *words):
    text = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False)
    missing = [w for w in words if w not in text]
    return not missing, 'without %s: %s' % (missing, text[:700])


def until(run, wait=60, every=0.3):
    end = time.time() + wait
    while True:
        try: value = run()
        except Exception as e: value, last = None, e
        if value: return value
        if time.time() > end: return value
        time.sleep(every)


class Machine(Rig):
    """Claude Code gets the hub's tools at once, not behind its ToolSearch."""
    def env(self): return dict(super().env(), ENABLE_TOOL_SEARCH='false')


def codex_login(rig, how):
    """What `codex login status` looks at; the fake model needs none. Codex
    0.180 says "API key configured" for a key, "Logged in" for an account."""
    part = lambda o: base64.urlsafe_b64encode(json.dumps(o).encode()).decode().rstrip('=')
    jwt = '.'.join([part({'alg': 'none'}), part({'email': 't@example.com', 'exp': 4102444800, 'https://api.openai.com/auth': {'chatgpt_plan_type': 'plus', 'chatgpt_account_id': 'acct'}}), 'x'])
    login = {'auth_mode': 'apikey', 'OPENAI_API_KEY': 'sk-fake'} if how == 'apikey' else {
        'auth_mode': 'chatgpt', 'OPENAI_API_KEY': None, 'last_refresh': '2026-12-31T00:00:00Z',
        'tokens': {'id_token': jwt, 'access_token': jwt, 'refresh_token': 'fake', 'account_id': 'acct'}}
    with open(rig.home + '/.codex/auth.json', 'w') as f: f.write(json.dumps(login))


class Pair:
    """a and b, each linked to the other under its letter."""
    def __init__(self, name, dispatch=True):
        self.a, self.b = Machine('linked-%s-a' % name), Machine('linked-%s-b' % name)
        self.dispatch = dispatch
        # The same project on both, as two clones of one origin.
        for rig in (self.a, self.b):
            with open(rig.home + '/.gitconfig', 'w') as f: f.write('[user]\nname = T\nemail = t@example.com\n[safe]\ndirectory = *\n')
        git(self.a.project, 'remote', 'add', 'origin', 'https://example.test/team/project.git')
        shutil.rmtree(self.b.project)
        git(self.a.root, 'clone', '-q', self.a.project, self.b.project)
        git(self.b.project, 'remote', 'set-url', 'origin', 'https://example.test/team/project.git')
        for rig in (self.a, self.b): codex_login(rig, 'apikey')
        git(self.b.project, 'config', 'user.name', 'T'); git(self.b.project, 'config', 'user.email', 't@example.com')

    def start(self):
        for rig in (self.a, self.b):   # the fake model that also writes a brief when asked
            rig.fake = subprocess.Popen(['python3', HERE + '/handoff_model.py', str(rig.model), rig.log])
        self.a.start(); self.b.start(); self.link()
        return self

    def link(self):
        made = {}
        for here, there, name in ((self.a, self.b, 'b'), (self.b, self.a, 'a')):
            p = there.cli('token', 'create', '--scope', 'operator', '--label', 'link to ' + name, '--json')
            made[name] = json.loads(p.stdout) if p.stdout.strip().startswith('{') else p.stdout.strip()
            token = made[name]['token'] if isinstance(made[name], dict) else made[name].split()[0]
            os.makedirs(here.config, exist_ok=True)
            path = here.config + '/peer-%s.token' % name
            with open(path, 'w') as f: f.write(token)
            os.chmod(path, 0o600)
            here.bus('federation.addPeer', {'name': name, 'url': 'ws://127.0.0.1:%d' % there.port, 'tokenFile': 'peer-%s.token' % name, 'dispatch': self.dispatch})
            made[name] = token
        # Each side says which of its links the other's credential belongs to.
        for rig, token, link in ((self.b, made['b'], 'a'), (self.a, made['a'], 'b')):
            p = rig.cli('token', 'bind-peer', token, link)
            if p.returncode: raise RuntimeError(p.stdout + p.stderr)
        self.linked()

    def known(self):
        """A project is known to a machine where a session of it ran."""
        for rig in (self.a, self.b):
            id = rig.launch('codex', 'SAY known'); rig.has(id, 'known'); rig.settled(id); rig.end(id)

    def linked(self, wait=60):
        up = lambda rig: all(p.get('connected') for p in rig.bus('federation.peers', {}))
        if not until(lambda: up(self.a) and up(self.b), wait): raise RuntimeError('not linked: %s %s' % (self.a.bus('federation.peers', {}), self.b.bus('federation.peers', {})))

    def close(self):
        self.a.close(); self.b.close()


def git(cwd, *args):
    p = subprocess.run(('git',) + args, cwd=cwd, capture_output=True, text=True)
    if p.returncode: raise RuntimeError('git %s: %s' % (args, p.stderr))
    return p.stdout.strip()


class Ear:
    """A second connection to a hub that keeps what it hears."""
    def __init__(self, rig, *topics):
        self.heard = []
        self.ws = ws_connect('ws://127.0.0.1:%d/bus' % rig.port, additional_headers={'Authorization': 'Bearer ' + rig.token}, max_size=None, proxy=None)
        self.ws.send(json.dumps({'op': 'subscribe', 'topics': list(topics)}))
        threading.Thread(target=self.run, daemon=True).start()

    def run(self):
        try:
            for f in self.ws:
                f = json.loads(f)
                if f.get('op') == 'event': self.heard.append(f['event'])
        except Exception: pass

    def close(self): self.ws.close()


def ask(n): return 'question-%d-mango\nTOOL echo $((1000+%d))-ran\nSAY answer-%d-kiwi' % (n, n, n)
def unasked(reply): return {k: v for k, v in reply.items() if k not in ('query', 'q')} if isinstance(reply, dict) else reply
def whole(value, n):
    """n questions with their answers. An answer is spelled in its question too, so it has to be there twice."""
    text = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False)
    missing = [w for i in range(1, n + 1) for w, times in (('question-%d-mango' % i, 1), ('answer-%d-kiwi' % i, 2)) if text.count(w) < times]
    return not missing, 'without %s: %s' % (missing, text[:700])
def said(n): return ['question-%d-mango' % i for i in range(1, n + 1)] + ['answer-%d-kiwi' % i for i in range(1, n + 1)]
