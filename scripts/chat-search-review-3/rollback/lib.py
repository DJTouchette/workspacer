"""Shared: an engine of any version on one folder, stand-in agents whose words name the message they answer, an oracle. Used by the other scripts here."""
import atexit, hashlib, json, mmap, os, random, re, shutil, signal, socket, sqlite3, subprocess, sys, time, urllib.parse, urllib.request, urllib.error, uuid

S = '/tmp/claude-0/s/685939380405/scratchpad'
NEW = os.environ.get('NEW', 'r3')  # the version under review
BIN = lambda v: '%s/bin/%s/release/claudemon' % (S, v)
ROOT = os.environ.get('COV_ROOTS', S + '/roots/r3/rollback')
SQ346 = ROOT + '/sq/sq346'  # a shell of SQLite 3.46.0, as the old engines have: gcc -w -O1 -D_GNU_SOURCE -I$D -o $COV_ROOTS/sq/sq346 sq346.c $D/sqlite3.c -lm -ldl -lpthread, D = libsqlite3-sys-0.30.1/sqlite3 (from static.crates.io)


def port():
    for _ in range(999):
        p = random.randrange(20000, 30000)
        with socket.socket() as s:
            try: s.bind(('127.0.0.1', p)); return p
            except OSError: pass


def stand_ins(home):
    """agents.py and agy, patched: a message with the word zu<code> is answered with zr<code>."""
    a = open(S + '/w/r3/services/claudemon/tests/support/agents.py').read()
    def sub(old, new, n=1):
        nonlocal a
        assert a.count(old) >= 1, old
        a = a.replace(old, new) if n == 0 else a.replace(old, new, n)
    sub("WORDS = 40", "WORDS = int(os.environ.get('WORDS', 12))\nTAG = ['']\ndef tag(p):\n    f = re.findall(r'zu([a-z]{8})', str(p)); TAG[0] = 'zr' + f[-1] if f else 'zrnothing'\n")
    sub("yield 't%d-%s%d ' % (turn, part, n)", "yield '%s-%s%d ' % (TAG[0], part, n)")
    sub("return ''.join('t%d-%s%d ' % (turn, part, n)", "return ''.join('%s-%s%d ' % (TAG[0], part, n)")
    sub("    turn = remembered(option('--session-id'))\n", "    turn = remembered(option('--session-id')); tag(option('-p'))\n")
    sub("            session = option('--session-id')\n            turn = remembered(session)\n", "            session = option('--session-id'); tag(prompt)\n            turn = remembered(session)\n")
    sub("            turn = remembered(session)\n            text = lambda", "            turn = remembered(session); tag(prompt)\n            text = lambda")
    sub("        turn = remembered('claude')\n", "        turn = remembered('claude'); tag(prompt)\n")
    sub("            turn = remembered('opencode')\n", "            turn = remembered('opencode'); tag(next(m for m in chat(session) if m['info']['id'] == asked)['parts'])\n")
    sub("        turn = remembered('codex')\n", "        turn = remembered('codex'); tag(prompt)\n")
    g = open(S + '/kit/agy').read()
    old = "say = '\\n'.join(re.findall(r'^\\s*SAY (.*)$', asked, re.M)) or ("
    assert old in g
    g = g.replace(old, "c = re.findall('zu([a-z]{8})', asked); say = ' '.join('zr%s-a%d' % (c[-1], n) for n in range(1, 13)) if c else (")
    for name, text in (('agent', a), ('claude', a), ('agy', g), ('agyacp', g.replace("if 'acp' not in sys.argv: sys.exit('stand-in knows only acp')", ''))):
        open(home + '/' + name, 'w').write(text); os.chmod(home + '/' + name, 0o755)


class Engine:
    def __init__(self, version, home, env=None, wait=60):
        HOMES.add(home); self.v, self.home, self.log = version, home, home + '/engine.log'
        os.makedirs(home + '/data', exist_ok=True)
        if not os.path.exists(home + '/agent'): stand_ins(home)
        if not os.path.exists(home + '/hook'): open(home + '/hook', 'w').write(str(port()))
        before = os.path.getsize(self.log) if os.path.exists(self.log) else 0
        keep = {k: v for k, v in os.environ.items() if not k.startswith(('CLAUDE', 'ANTHROPIC', 'CODEX'))}
        keep.update(HOME=home, WORKSPACER_USAGE_POLL_ON_BOOT='0', WKS_CLAUDE_BIN='/nonexistent/claude', RUST_LOG='claudemon=info', NO_COLOR='1', WORKSPACER_SHIM_BIN=S + '/bin/head/release/wks-shim',
                    PATH='/usr/local/bin:/usr/bin:/bin', **(env or {}))
        out = open(self.log, 'ab'); self.t0 = time.time(); self.before = before
        self.hub = os.environ.get('VIA_HUB') or not os.path.exists(BIN(version)); api = port() if self.hub else 0; hook = open(home + '/hook').read()
        cmd = [BIN(version), 'serve', '--hook-port', hook, '--api-port', '0', '--db-path', home + '/data/state.db']
        if self.hub:  # the real `workspacer serve`, engine inside
            cmd = ['%s/bin/%s/dev/workspacer-rust' % (S, version), '--config-dir', home + '/config', '--token', 'cov-owner-token-0123456789abcdef0123456789abcdef', '--hub-port', str(port()), 'serve', '--claudemon-api-port', str(api), '--claudemon-hook-port', hook,
                   '--mcp-port', str(port()), '--claudemon-db-path', home + '/data/state.db', '--data-dir', home + '/data', '--home-dir', home, '--examples-dir', '']
            self.base = 'http://127.0.0.1:%d' % api
        self.p = subprocess.Popen(cmd, env=keep, stdout=out, stderr=out, cwd=home, start_new_session=True)
        if not self.hub: self.base = None
        while not self.base:
            text = self.logged()
            if 'api_addr=' in text: self.base = 'http://' + text.split('api_addr=')[1].split()[0]
            elif self.p.poll() is not None: raise RuntimeError('engine %s ended: %s' % (version, text[-2000:]))
            elif time.time() - self.t0 > wait: raise RuntimeError('engine %s does not listen: %s' % (version, text[-2000:]))
            else: time.sleep(.02)
        while True:
            try: self.problem = self.raw('/health')[1].get('x-workspacer-chats'); break
            except OSError:
                time.sleep(.02)
                if self.p.poll() is not None or time.time() - self.t0 > wait: raise RuntimeError('%s is not up: %s' % (version, self.logged()[-2000:]))
        self.ready = round(time.time() - self.t0, 2)

    def logged(self): 
        with open(self.log, 'rb') as f: f.seek(self.before); return f.read().decode(errors='replace')
    def warnings(self): return [l[28:280] for l in self.logged().splitlines() if (' WARN ' in l or ' ERROR ' in l or 'panicked' in l) and 'turn checkpoints' not in l]

    def raw(self, path, body=None, timeout=60):
        req = urllib.request.Request(self.base + path, None if body is None else json.dumps(body).encode(), {'content-type': 'application/json'})
        try:
            with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=timeout) as r: return r.status, r.headers, r.read()
        except urllib.error.HTTPError as e: return e.code, e.headers, e.read()

    def get(self, path, body=None):
        s, _, d = self.raw(path, body)
        try: return s, json.loads(d)
        except ValueError: return s, d.decode(errors='replace')

    def search(self, q, limit=100): return self.get('/search?' + urllib.parse.urlencode({'q': q, 'limit': limit}))[1]
    def items(self, id):
        s, r = self.get('/sessions/%s/conversation' % id)
        return r.get('items', []) if s == 200 else None if s == 404 else 'status %s %s' % (s, str(r)[:200])
    def mode(self, id): s, r = self.get('/sessions/' + id); return r.get('mode') if s == 200 else None
    def until(self, f, wait=30):
        t = time.time()
        while time.time() - t < wait:
            if f(): return True
            time.sleep(.1)
        return False

    def kill(self): self.p.kill(); self.p.wait()
    def stop(self):
        self.p.send_signal(signal.SIGTERM)
        try: self.p.wait(40)
        except subprocess.TimeoutExpired: print('  ! engine did not stop in 40 s'); self.kill()

    def launch(self, kind, id, first, resume=False, **more):
        """kind: provider, or provider-pty for its terminal. (status, reply)"""
        prov, _, pty = kind.partition('-'); h = self.home
        if kind == 'claude-pty':
            return self.get('/sessions/spawn', {'argv': [h + '/claude', '--resume' if resume else '--session-id', id], 'cwd': h, 'session_id': id, 'first_message': first, **more})
        b = {'provider': prov, 'cwd': h, 'session_id': id, 'first_message': first, 'bin': h + '/agent', 'yolo': True, **more}
        if prov == 'antigravity': b['bin'] = h + '/agy'
        if prov == 'acp': b.update(bin=h + '/agyacp', acp_agent='stub')
        if kind in ('codex', 'pi'): b['transport'] = 'stream'
        if resume: b['resume'] = id
        return self.get('/sessions/spawn-managed', b)
    def say(self, id, text): return self.get('/sessions/%s/message' % id, {'text': text})
    def end(self, id):
        self.get('/sessions/%s/signal' % id, {'signal': 'SIGTERM'})
        return self.until(lambda: self.mode(id) in ('stopped', None), 15)


def kill_all(home):
    """Everything this folder started, by its HOME."""
    want = ('HOME=' + home).encode()
    for pid in filter(str.isdigit, os.listdir('/proc')):
        try:
            if int(pid) != os.getpid() and want in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0'): os.kill(int(pid), 9)
        except (OSError, ValueError): pass


signal.signal(signal.SIGTERM, lambda *_: sys.exit('ended from outside'))
HOMES = set(); atexit.register(lambda: [kill_all(h) for h in HOMES])


class Rows(list):
    def fetchone(self): return self[0] if self else None
    def fetchall(self): return self


class db:
    """Reads only, each with a connection of its own that is closed at once: one left open here over a restart of the engine reads a -wal that is gone ("malformed")."""
    def __init__(self, home, name='chats.db'): self.path = 'file:%s/data/%s?mode=ro' % (home, name)
    def execute(self, sql, params=()):
        c = sqlite3.connect(self.path, uri=True, timeout=30)
        try: return Rows(c.execute(sql, params).fetchall())
        finally: c.close()
    def close(self): pass


def digest(home, ix=True):
    """{(session, agent): hash} of every chat and item."""
    c, out = db(home), {}
    for row, sid, agent in c.execute('SELECT rowid, session_id, agent_id FROM chats').fetchall():
        h = hashlib.sha256()
        for item in c.execute('SELECT id, seq, kind, at, body, source FROM items WHERE chat=? ORDER BY id', (row,)): h.update(repr(item).encode())
        out[sid, agent] = h.hexdigest()
    c.close(); return out


def same(a, b, but=()):
    """Chats lost, changed and new from a to b, without the sessions in `but`."""
    a, b = ({k: v for k, v in x.items() if k[0] not in but} for x in (a, b))
    return {'lost': [k for k in a if k not in b], 'changed': [k for k in a if k in b and a[k] != b[k]], 'new': [k for k in b if k not in a]}


def sound(home, name='chats.db'):
    try: c = db(home, name); return c.execute('PRAGMA integrity_check(5)').fetchall()[0][0]
    except sqlite3.DatabaseError as e: return str(e)


def behind(home):
    """Chats that are not wholly in the index; None without one."""
    c = db(home)
    try: return c.execute('SELECT COUNT(*) FROM chats c LEFT JOIN search_chats s ON s.chat=c.rowid WHERE s.seq IS NOT c.seq').fetchone()[0]
    except sqlite3.DatabaseError as e: return str(e)
    finally: c.close()


def raw_has(home, words, files=('chats.db', 'state.db')):
    """{file: [words in its bytes]}, the -wal too."""
    out = {}
    for name in files:
        for end in ('', '-wal'):
            p = '%s/data/%s%s' % (home, name, end)
            if os.path.exists(p) and os.path.getsize(p):
                with open(p, 'rb') as f: data = f.read()
                hit = [w for w in words if w.encode() in data]
                if hit: out[name + end] = hit
    return out


def code(rng=random): return ''.join(rng.choice('abcdefghijklmnopqrstuvwxyz') for _ in range(8))


def said(items):
    """The chat as the codes in it: u:code for a message, a:code for each reply."""
    if not isinstance(items, list): return items
    out = []
    for i in items:
        t = i.get('text') or ''
        if i['kind'] == 'user_message': out += ['u:' + c for c in re.findall('zu([a-z]{8})', t)]
        if i['kind'] == 'assistant_text': out += ['%s:%s%s' % (p, c, '' if whole(t, c, p) else ' CUT') for c, p in dict.fromkeys(re.findall(r'zr([a-z]{8})-([ab])\d', t))]
    return out


def whole(text, c, p, n=12): return re.findall(r'zr%s-%s(\d+)' % (c, p), text) == [str(k) for k in range(1, n + 1)]


class Oracle:
    """What must be in each chat. s[id] = dict(kind, codes, gone, by, running)"""
    def __init__(self): self.s, self.deleted = {}, {}

    def want(self, id):
        r = self.s[id]; two = r['kind'] not in ('antigravity', 'acp')
        return [x for c in r['codes'] for x in (['u:' + c, 'a:' + c] + (['b:' + c] if two else []))]

    def check(self, e, label, wait=8, search=True):
        """Every chat by its conversation, then by search. Prints only what is wrong; returns the number of faults."""
        bad = []
        for id, r in self.s.items():
            want, t = self.want(id), time.time(); got = None
            while time.time() - t < wait:
                got = said(e.items(id))
                if got == want: break
                time.sleep(.3)
            if got != want:
                if isinstance(got, list):
                    lost = [x for x in want if x not in got]; more = [x for x in got if x not in want]; twice = sorted({x for x in got if got.count(x) > 1})
                    what = 'lost %s, too much %s, twice %s%s' % (lost, more, twice, '' if lost or more or twice else ', order %s want %s' % (got, want))
                else: what = got
                bad.append('%s %s chat: %s' % (r['kind'], id[:8], what))
        for id, kind in self.deleted.items():
            got = e.items(id)
            if got and e.v == 'main' and kind[0].startswith('codex'): print('      (main shows the deleted %s %s from Codex\'s own file, as it does for its own deletes)' % (kind[0], id[:8]))
            elif got: bad.append('%s %s DELETED but shown: %s' % (kind[0], id[:8], said(got)))
        if search:
            words = [(p + c, id, r['kind']) for id, r in self.s.items() for c in r['codes'] for p in ('zu', 'zr')]
            left = words; t = time.time(); silent = []
            while left and time.time() - t < 45:
                now = []
                for w, id, kind in left:
                    a = e.search(w)
                    if not any(h['session_id'] == id for h in a.get('results', [])):
                        now.append((w, id, kind))
                        if not a.get('incomplete'): silent.append((w, kind, id[:8], round(time.time() - e.t0, 1), e.mode(id)))
                left = now
                if left: time.sleep(.5)
            self.found_s = round(time.time() - e.t0, 1)
            if left: bad.append('NOT FOUND by search: %s' % [(w, k, i[:8]) for w, i, k in left])
            if silent: bad.append('search was SILENT (no `incomplete`) about: %s' % silent[:6])
            never = [(p + c, id) for id, r in self.s.items() for c in r['gone'] for p in ('zu', 'zr')] + [(p + c, id) for id, k in self.deleted.items() for c in k[1] for p in ('zu', 'zr')]
            for w, id in never:
                h = [x for x in e.search(w).get('results', []) if x['session_id'] == id]
                if h: bad.append('%s is FOUND but is gone: %s' % (w, [(x['session_id'][:8], (self.s.get(id) or {'kind': 'deleted'})['kind']) for x in h]))
        print('%-5s %-38s %d chats, %d gone%s' % ('FAIL' if bad else 'ok', label, len(self.s), len(self.deleted), ', all found %ss after the start' % self.found_s if search else ''), flush=True)
        for b in bad: print('      ' + b, flush=True)
        return bad
