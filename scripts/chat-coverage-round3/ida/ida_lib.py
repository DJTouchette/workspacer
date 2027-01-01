"""Shared by ida_*.py: a rig whose state.db gets made-up stopped sessions with
made-up transcripts (modelled on the real ones the rig wrote), and readers of
chats.db that do not go through the engine."""
import sys
sys.path.insert(0, '/home/user/rev/cov/scripts/chat-coverage')
import rig as rig_module
from rig import *
import glob, random, sqlite3, signal as _signal
_signal.signal(_signal.SIGTERM, lambda *_: sys.exit(1))

NEW, C27, D86 = ('/home/user/rev/bin/' + b for b in ('new', 'c27', 'd86'))
bad = []


def check(ok, what, seen=''):
    print('%-4s %s%s' % ('ok' if ok else 'FAIL', what, '' if ok else ' | ' + str(seen)[:900]), flush=True)
    if not ok: bad.append(what)
    return ok


def stamp(n): return '2026-12-%02dT%02d:%02d:%02d.%03dZ' % (1 + n // 86400000 % 28, n // 3600000 % 24, n // 60000 % 60, n // 1000 % 60, n % 1000)


class IdaRig(Rig):
    def seed(self):
        """An empty state.db, by a start and an orderly stop."""
        self.start(); self.stop(); return self

    def projects(self):
        d = self.home + '/.claude/projects/' + self.project.replace('/', '-').replace('.', '-'); os.makedirs(d, exist_ok=True); return d

    def file_of(self, id): return self.projects() + '/%s.jsonl' % id

    def db(self, name='state'): c = sqlite3.connect(self.root + '/data/%s.db' % name, timeout=20); c.row_factory = sqlite3.Row; return c

    def add(self, id, provider='claude', path=None, age=0, prompts=3, transport='stream', **more):
        """A stopped session of History, written while the engine is down."""
        now = int(time.time()) - age
        row = dict(id=id, name='project', project='project', cwd=self.project, worktree_path=self.project, state='working', created_at=now - 60, last_event_at=now,
                   tool_call_count=1, transcript_path=path, provider=provider, transport=transport, first_prompt='made up' if provider == 'claude' else None, user_prompt_count=prompts, ended_at=now, config_root=self.home + '/.claude' if provider == 'claude' else None,
                   last_turn='{"outcome":"finished","reply":"x","at":%d}' % (now * 1000))
        row.update(more); c = self.db(); c.execute('insert into sessions (%s) values (%s)' % (','.join(row), ','.join('?' * len(row))), list(row.values())); c.commit(); c.close()
        return id

    def one(self, sql, *args, db='chats'):
        try: c = self.db(db); r = [tuple(x) for x in c.execute(sql, args)]; c.close(); return r
        except sqlite3.Error as e: return [('ERROR %s' % e,)]

    def saved(self, id, agent=''):
        """[(kind, text)] straight from chats.db"""
        out = []
        for kind, body in self.one("select i.kind, i.body from items i join chats c on c.rowid=i.chat where c.session_id=? and c.agent_id=? order by i.id", id, agent):
            b = json.loads(body); out.append((kind, b.get('text') or b.get('content') or b.get('id') or b.get('name') or b.get('action') or ''))
        return out

    def importing(self): return self.http('GET', '/chats/import')[1]

    def import_all(self, wait=120):
        """Asks for an import of all and waits for its end."""
        self.http('POST', '/chats/import'); time.sleep(0.3); end = time.time() + wait
        while time.time() < end:
            s = self.importing()
            if not s.get('running'): return s
            time.sleep(0.3)
        return s

    def left_behind(self, *words):
        """Every file under the data folder that holds one of the words."""
        out = []
        for d, _, fs in os.walk(self.root + '/data'):
            for f in fs:
                try: b = open(d + '/' + f, 'rb').read()
                except OSError: continue
                out += [(os.path.relpath(d + '/' + f, self.root), w) for w in words if w.encode() in b]
        return out


class Tree:
    """Rows of a Claude transcript, as 2.1.358 writes them."""
    def __init__(self, tag=''): self.rows, self.n, self.tag = [], 0, tag

    def _row(self, kind, parent, **more):
        self.n += 1; id = str(uuid.uuid5(uuid.NAMESPACE_OID, '%s-%d' % (self.tag, self.n)))
        self.rows.append(dict(dict(parentUuid=parent, isSidechain=False, type=kind, uuid=id, timestamp=stamp(self.n * 1000), userType='external', cwd='/x', sessionId=self.tag or 's', version='2.1.358'), **more)); return id

    def user(self, parent, text=None): return self._row('user', parent, message=dict(role='user', content=text or 'U%s-%d' % (self.tag, self.n + 1)))
    def reply(self, parent, text=None): return self._row('assistant', parent, message=dict(id='msg_%s_%d' % (self.tag, self.n + 1), type='message', role='assistant', model='claude-opus-5-6', content=[dict(type='text', text=text or 'A%s-%d' % (self.tag, self.n + 1))], usage=dict(input_tokens=1, output_tokens=1)))
    def call(self, parent): return self._row('assistant', parent, message=dict(id='msg_%s_%d' % (self.tag, self.n + 1), type='message', role='assistant', model='claude-opus-5-6', content=[dict(type='tool_use', id='toolu_%s_%d' % (self.tag, self.n + 1), name='Bash', input=dict(command='c%d' % self.n))]))
    def result(self, parent, call): return self._row('user', parent, message=dict(role='user', content=[dict(type='tool_result', tool_use_id=call, content='R%s-%d' % (self.tag, self.n + 1))]))
    def between(self, parent): return self._row('system', parent, subtype='turn_duration', durationMs=5)
    def lines(self, a=0, b=None): return ''.join(json.dumps(r, separators=(',', ':')) + '\n' for r in self.rows[a:b])


def said(row):
    c = (row.get('message') or {}).get('content'); return row['type'] == 'user' and isinstance(c, str)


def is_base(row): return row['type'] == 'assistant' or row['type'] == 'user' and not said(row)


def expected(rows):
    """What of a transcript is in the chat, straight from the definition: of the
    user's messages that come after the same row, one whose own branch ended
    before a later one was written is gone, with all that follows it."""
    at = {r['uuid']: i for i, r in enumerate(rows)}; parent = [at.get(r['parentUuid']) for r in rows]
    def base(i):
        """The reply or result (or a tree's first row) that message i answers."""
        p = parent[i]
        while p is not None and not is_base(rows[p]) and parent[p] is not None: p = parent[p]
        return p
    ends = list(range(len(rows)))
    for i in range(len(rows) - 1, -1, -1):
        if parent[i] is not None: ends[parent[i]] = max(ends[parent[i]], ends[i])
    gone = set(); says = [i for i, r in enumerate(rows) if said(r) and parent[i] is not None]; bases = {i: base(i) for i in says}; newest = {bases[i]: i for i in says}
    for i in says:
        if ends[i] < newest[bases[i]]: gone.add(i)
    for i in range(len(rows)):
        if parent[i] in gone: gone.add(i)
    return [text_of_row(r) for i, r in enumerate(rows) if i not in gone and text_of_row(r)]


def text_of_row(r):
    c = (r.get('message') or {}).get('content')
    if isinstance(c, str): return c
    if not c: return None
    return c[0].get('text') or c[0].get('id') or c[0].get('content')


def report(name):
    if sys.exc_info()[0]: bad.append('ended by %s' % (sys.exc_info()[1],))
    print('== %s: %s' % (name, 'all held' if not bad else '%d FAILED: %s' % (len(bad), bad)), flush=True)
