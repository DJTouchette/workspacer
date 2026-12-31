"""Shared by the agents_*.py tests: a result table and what they ask of a rig."""
import re, sys, threading
from rig import *

signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))     # `timeout` too gets its rig closed
HUB_TOOLS = ['claude', 'codex', 'copilot', 'acp']   # get the hub's own MCP tools here


class AgentsRig(Rig):
    """Claude Code gets the hub's tools at once, not behind its ToolSearch."""
    def env(self): return dict(super().env(), ENABLE_TOOL_SEARCH='false')

    def settle_in(self, config):
        """OpenCode installs a plugin package into a new config folder, and a
        prompt can wait two minutes for that: it is there from an earlier run."""
        super().settle_in(config)
        kept, mine = ROOTS + '/opencode-plugin', self.home + '/.config/opencode'
        if os.path.isdir(kept): shutil.copytree(kept, mine, dirs_exist_ok=True)

    def close(self):
        super().close()
        kept, mine = ROOTS + '/opencode-plugin', self.home + '/.config/opencode'
        if not os.path.isdir(kept) and os.path.exists(mine + '/package-lock.json'):
            shutil.copytree(mine, kept, ignore=shutil.ignore_patterns('opencode.json*'))

    def start(self, *a, **k):
        """Serve gives up when it is not ready in 20 s, which a loaded machine
        reaches: said, and tried again."""
        if not self.fake or self.fake.poll() is not None:
            self.fake = subprocess.Popen(['python3', HERE + '/agents_model.py', str(self.model), self.log])
        for n in range(3):
            began = time.time()
            try:
                super().start(*a, **k)
                if time.time() - began > 8: print('     serve was up after %.0f s' % (time.time() - began), flush=True)
                return self
            except RuntimeError as e:
                if 'readiness timed out' not in str(e) or n == 2: raise
                print('     serve gave up after %.0f s: backend readiness timed out; again' % (time.time() - began), flush=True)


class Table:
    """One line a check; `why` is what was seen when it failed."""
    def __init__(self, area):
        self.area, self.rows = area, []

    def check(self, feature, provider, phase, run):
        start = time.time()
        try:
            said = run()
            ok, why = said if isinstance(said, tuple) else (bool(said), '' if said else 'false')
        except Exception as e:
            ok, why = False, '%s: %s' % (type(e).__name__, e)
        self.rows.append(dict(feature=feature, provider=provider, phase=phase, ok=bool(ok), why=str(why)[:1500], s=round(time.time() - start, 1)))
        print('%-4s %-12s %-14s %-46s %s' % ('ok' if ok else 'FAIL', provider, phase, feature, '' if ok else str(why)[:700].replace('\n', ' | ')), flush=True)
        return bool(ok)

    def save(self, rig):
        json.dump(self.rows, open('%s/%s.json' % (rig.root, self.area), 'w'), indent=1)
        print('%s: %d checks, %d failed' % (self.area, len(self.rows), sum(not r['ok'] for r in self.rows)), flush=True)


def holds(value, *words):
    text = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False)
    missing = [w for w in words if w not in text]
    return not missing, 'without %s: %s' % (missing, text[:1200])


def lacks(value, *words):
    text = value if isinstance(value, str) else json.dumps(value, ensure_ascii=False)
    there = [w for w in words if w in text]
    return not there, 'has %s: %s' % (there, text[:1200])


def both(*parts):
    return all(p[0] for p in parts), ' && '.join(p[1] for p in parts if not p[0])


def until(run, wait=30, every=0.3):
    """`run()` until it is true (or a true tuple), or its last answer."""
    end = time.time() + wait
    while True:
        try: said = run()
        except Exception as e: said = (False, repr(e))
        if (said[0] if isinstance(said, tuple) else said) or time.time() > end: return said
        time.sleep(every)


def results(rig, id):
    """What the tools gave the agent, oldest first (from its chat)."""
    return [i.get('content') if isinstance(i.get('content'), str) else json.dumps(i.get('content')) for i in rig.items(id) if i['kind'] == 'tool_result']


def shot(rig, id, text, wait=90):
    """Sends `text` and returns the items it led to, once the agent rests."""
    before = len(rig.items(id)); mark = 'end-%s' % uuid.uuid4().hex[:8]
    rig.say(id, text + '\nSAY ' + mark)
    if not rig.has(id, mark, wait): raise RuntimeError('no answer; chat ends %s' % str(rig.chat(id)[-4:])[:800])
    rig.settled(id)
    return rig.items(id)[before:]


def tool_said(items):
    return '\n'.join(i['content'] if isinstance(i.get('content'), str) else json.dumps(i.get('content')) for i in items if i['kind'] == 'tool_result')


class Outside:
    """`workspacer mcp` over stdio, as an MCP client Workspacer did not start."""
    def __init__(self, rig):
        self.n, self.replies, self.news = 1, {}, []
        self.p = subprocess.Popen(rig.command('mcp'), env=rig.env(), cwd=rig.project, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open(rig.root + '/outside.log', 'a'), text=True)
        threading.Thread(target=self.read, daemon=True).start()
        self.answer(self.post('initialize', {'protocolVersion': '2025-06-18', 'capabilities': {}, 'clientInfo': {'name': 'o', 'version': '1'}}))
        self.p.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n'); self.p.stdin.flush()

    def read(self):
        for line in self.p.stdout:
            r = json.loads(line)
            if 'id' in r: self.replies[r['id']] = r
            else: self.news.append(r)

    def post(self, method, params):
        self.n += 1
        self.p.stdin.write(json.dumps({'jsonrpc': '2.0', 'id': self.n, 'method': method, 'params': params}) + '\n'); self.p.stdin.flush()
        return self.n

    def answer(self, n, wait=90):
        end = time.time() + wait
        while n not in self.replies:
            if time.time() > end or self.p.poll() is not None: raise RuntimeError('no answer from workspacer mcp (exit %s)' % self.p.poll())
            time.sleep(0.05)
        return self.replies[n]

    def begin(self, tool, **args): return self.post('tools/call', {'name': tool, 'arguments': args})

    def end(self, n, wait=90):
        r = self.answer(n, wait)
        if 'error' in r: return 'ERROR ' + json.dumps(r['error'])
        return ('ERROR ' if r['result'].get('isError') else '') + '\n'.join(c.get('text', '') for c in r['result']['content'])

    def call(self, tool, **args): return self.end(self.begin(tool, **args))
    def close(self): self.p.kill()
