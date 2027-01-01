"""What the history_*.py probes share: cody_lib's rig with hist_model.py, the chat in one plain form, and its comparison
with an import of the same rollouts into an empty chats.db (`judge`)."""
import os, sys
os.environ.setdefault('COV_BIN', '/home/user/rev/bin/p8'); os.environ.setdefault('COV_NO_CLAUDE', '1'); os.environ.setdefault('COV_ROOTS', '/home/user/rev/roots/history/one')
sys.path.insert(0, '/home/user/rev/cody')
import cody_lib
from cody_lib import *
OWN = os.path.dirname(os.path.abspath(__file__))
OLD = {'timestamp', 'seq', 'ts', 'at', 'time'}


class HistRig(CodyRig):
    def __init__(self, name, t, ids='unique', **k): self.t = t; super().__init__('h-%s-%s' % (name, t), ids, **k); c = self.home + '/.codex/config.toml'; x = open(c).read(); open(c, 'w').write(x + ('' if 'migrations' in x else '[notice.model_migrations]\n"gpt-5.4" = "gpt-5.6-terra"\n'))   # an older Codex asks first

    def start(self, *a, **k):
        if not self.fake or self.fake.poll() is not None:
            self.fake = subprocess.Popen(['python3', OWN + '/hist_model.py', str(self.model), self.log, self.ids]); time.sleep(.3)
        return super().start(*a, **k)

    def requests(self, since=0):
        out = []
        for l in open(self.log) if os.path.exists(self.log) else ():
            try: out.append(json.loads(l))
            except ValueError: pass     # is being written
        return out[since:]

    def revert(self, id, mid):
        """Right after a start the thread is not open yet."""
        for n in range(20):
            try: return self.bus('sessions.revert', {'sessionId': id, 'userMessageId': mid})
            except Refused as e:
                if 'not open yet' not in str(e) or n == 19: raise
                time.sleep(.5)

    def first(self, message='Q1 a\nTOOL echo m-1\nSAY end-1', end='end-1', **k):
        id = self.launch('codex', message, transport=self.t, **k); self.has(id, end, 60); self.settled(id); time.sleep(.3); return id

    def turn(self, id, message, end, wait=60):
        self.say(id, message); ok = self.has(id, end, wait); self.settled(id)
        if not ok: check('the turn that ends with %s' % end, '      it did not: %s' % self.chat(id)[-3:])

    def resume(self, id): self.launch('codex', None, resume=id, transport=self.t); self.settled(id); time.sleep(1)

    def until(self, f, wait=30):
        end = time.time() + wait
        while time.time() < end:
            v = f()
            if v: return v
            time.sleep(.1)

    def switch(self, build):
        """The next engine is this build; agents and their shims live on."""
        rig_module.BIN = '/home/user/rev/bin/' + build

    def mid(self, id, start): return next((i.get('uuid') or i.get('message_id') for i in self.items(id) if (i.get('text') or '').startswith(start)), None)


def plain(items):
    out = []
    for i in items:
        k = i['kind']
        if k == 'tool_use': t = '%s %s' % (i.get('name'), mark(i.get('input')))
        elif k == 'tool_result': t = mark(i.get('content')) + (' ERROR' if i.get('is_error') else '')
        else: t = i['text'] if 'text' in i else json.dumps({a: b for a, b in i.items() if a not in OLD and not a.endswith(('id', 'uuid')) and a != 'kind'}, sort_keys=True)
        if i.get('questions'): t += ' ?%d' % len(i['questions'])
        out.append((k, re.sub(r'^.*?(?=Q\d+ )', '', t, flags=re.S).strip() if k == 'user_message' else t))
    return out


def show(l, n=60): return ' | '.join('%s:%s' % ({'user_message': 'U', 'assistant_text': 'A', 'tool_use': 'C', 'tool_result': 'O', 'reasoning': 'R'}.get(k, k), (t[:n] if len(t) <= n else t[:n // 2] + '…' + t[-n // 2:]).replace('\n', '\\')) for k, t in l)


def differ(got, want, a='want', b='got'):
    import difflib
    if got == want: return ''
    return '\n'.join('      ' + l[:230] for l in difflib.unified_diff([str(x) for x in want], [str(x) for x in got], a, b, lineterm='', n=1))


def judge(r, ids, what='', ignore=()):
    """All ended; each chat as saved against one imported anew; then the same after that engine starts again. `ignore`:
    kinds that only a live engine knows of."""
    for id in ids:
        if r.row(id).get('mode', 'stopped') != 'stopped': r.end(id)
    time.sleep(1); was = {id: plain(whole(r, id)) for id in ids}; r.stop(); r.start()
    for n, id in enumerate(ids): check('%s chat %d: after stop and start' % (what, n), differ(plain(whole(r, id)), was[id]))
    r.anew(); ok = True
    for n, id in enumerate(ids):
        new = plain(whole(r, id)); f = lambda l: [x for x in l if x[0] not in ignore and not (x[0] == 'assistant_text' and x[1].endswith(' ') and x not in new)]   # an answer that was cut off: a known limit
        gone = [x for x in new if 'm-fo-' in x[1] and x not in was[id]]
        if gone: print('     (known limit: only the file has %s)' % [x for _, x in gone][::2]); new = [x for x in new if x not in gone]
        ok &= check('%s chat %d: as an import' % (what, n), differ(f(was[id]), f(new), 'import', 'saved'))
    return was


def done(r):
    log = open(r.root + '/serve.log').read()
    for w in ('panicked', 'could not be brought up'):
        if w in log: check('serve.log', '      ' + next(l for l in log.splitlines() if w in l)[:300])
    print('%d bad' % len(bad), flush=True)


class Outside:
    """Codex's own app-server beside Workspacer, as its terminal and the IDE use it: turns, going back, compacting."""
    def __init__(self, r, thread, resume=True):
        self.r, self.thread, self.n = r, thread, 1; self.p = subprocess.Popen([rig_module.CLIS + '/codex', 'app-server'], cwd=r.project, env=r.env(), stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        self.ask('initialize', {'clientInfo': {'name': 'x', 'version': '1'}, 'capabilities': {'experimentalApi': True}}); self.p.stdin.write('{"method":"initialized"}\n'); self.p.stdin.flush()
        for n in range(20 * resume):   # Codex 0.180 lets one write at a time
            self.back_ = m = self.ask('thread/resume', {'threadId': thread, 'approvalPolicy': 'never', 'sandbox': 'danger-full-access'}, quiet=n < 19)
            if 'result' in m: break
            time.sleep(1)
        self.is_in = not resume or 'result' in m

    def until(self, ok):
        for l in self.p.stdout:
            m = json.loads(l)
            if ok(m): return m

    def ask(self, method, params, quiet=False):
        self.n += 1; n = self.n; self.p.stdin.write(json.dumps({'id': n, 'method': method, 'params': params}) + '\n'); self.p.stdin.flush(); m = self.until(lambda m: m.get('id') == n)
        if (m is None or 'error' in m) and not quiet: print('  outside', method, str(m)[:300])
        return m

    def turn(self, text): self.ask('turn/start', {'threadId': self.thread, 'input': [{'type': 'text', 'text': text}]}); return self.until(lambda m: m.get('method') == 'turn/completed')

    def back(self, text):
        """The turn that says `text` and all behind it are taken back: as the versions before 0.155 do, or to before the turn."""
        t = self.ask('thread/read', {'threadId': self.thread, 'includeTurns': True})['result']['thread']['turns']; at = next(n for n, x in enumerate(t) if text in json.dumps(x['items']))
        m = self.ask('thread/rollback', {'threadId': self.thread, 'numTurns': len(t) - at}, quiet=True)
        return self.ask('thread/revert', {'threadId': self.thread, 'beforeTurnId': t[at]['id']}) if 'error' in (m or {'error': 1}) else m

    def compact(self): self.ask('thread/compact/start', {'threadId': self.thread}); return self.until(lambda m: m.get('method') == 'turn/completed')

    def close(self): time.sleep(.4); self.p.terminate(); self.p.wait()


def thread_of(r, id):
    """The id of the Codex thread of a session."""
    return json.load(open(r.home + '/.workspacer/codex-threads/%s.json' % id))['thread_id']


def lost(before, after):
    """What is gone of `before`, or moved: '' if it is all there, in its order."""
    it, gone = list(after), []; at = 0
    for x in before:
        try: at = it.index(x, at) + 1
        except ValueError: gone.append(x)
    twice = [x for x in set(after) if after.count(x) > max(1, before.count(x)) and x[0] != 'compaction']
    return '\n'.join('      gone or moved: %s' % (str(x)[:200]) for x in gone) + ('\n' if gone and twice else '') + '\n'.join('      more often than before: %s' % str(x)[:200] for x in twice)


def forget_place(r, ids=None):
    """Takes the place out of the chats' rows, with the engine off: the next reading settles all of the chat against all of the file."""
    import sqlite3
    d = sqlite3.connect(r.root + '/data/chats.db')
    for n, sid, c in d.execute('select rowid, session_id, cursor from chats').fetchall():
        if c and (not ids or sid in ids): c = json.loads(c); c.pop('files', None); d.execute('update chats set cursor = ? where rowid = ?', (json.dumps(c), n))
    d.commit(); d.close()
