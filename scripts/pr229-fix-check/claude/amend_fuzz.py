#!/usr/bin/env python3
"""Made-up Claude transcripts of one stopped session (up to 3 files), written in pieces: messages, replies, calls side by
side, results that come late, out of order or twice, API errors, rewinds (to any message, also the first), /clear, going
back to an earlier file, /branch (rows copied with their uuids), /compact. After each piece the chat is opened, sometimes
after a kill of the engine, and compared with a model of its own; a reader with `since` follows along. At the end an
import of the same files into an empty chats.db has to say the same.
   amend_fuzz.py <seed> [trees] [--steps '<ops>'] [--plain]    --plain: one file, no clear, branch or compact"""
import argparse, sys
sys.path.insert(0, '/home/user/rev/ida')
from ida_lib import *
P = argparse.ArgumentParser(); P.add_argument('seed', type=int); P.add_argument('trees', type=int, nargs='?', default=12); P.add_argument('--steps'); P.add_argument('--plain', action='store_true'); P.add_argument('--no', default='')
A = P.parse_args(); R = random.Random(A.seed); BUILD = os.path.basename(rig_module.BIN); rig = IdaRig('amend-%d-%s' % (A.seed, BUILD)); T0 = time.time() - 40000
no = set(filter(None, A.no.split(',')))


def tool_id(w):
    """As the real ones: an id with a number at its end counts as one that a local model may use again."""
    return 'toolu_01' + uuid.uuid5(uuid.NAMESPACE_OID, '%d %s' % (A.seed, w)).hex[:22] + 'xQ'


class File:
    def __init__(self, id): self.id, self.rows, self.tip, self.items, self.wrote = id, [], None, [], 0


class Talk:
    """A session: its files, and what its chat is to say."""
    def __init__(self, n):
        self.n, self.id, self.t, self.k, self.moved = n, str(uuid.uuid4()), 0, 0, False; self.silent = False; self.loose = False; self.files = [File(self.id)]; self.cur = self.files[0]; self.chat = []; self.ops = []; self.open = []; self.root()
    def stamp(self): self.t += 1; return time.strftime('%Y-%m-%dT%H:%M:%S', time.gmtime(T0 + self.t)) + '.%03dZ' % (self.t % 1000)
    def row(self, kind, parent='tip', **more):
        f = self.cur; u = more.pop('uuid', None) or str(uuid.UUID(int=R.getrandbits(128), version=4))
        f.rows.append(dict(dict(parentUuid=f.tip if parent == 'tip' else parent, isSidechain=False, type=kind, uuid=u, timestamp=self.stamp(), userType='external', cwd=rig.project, sessionId=f.id, version='2.1.358'), **more)); f.tip = u; return u
    def root(self): self.row('system', None, subtype='turn_duration', durationMs=5)
    def name(self, kind): self.k += 1; return '%s%d.%d' % (kind, self.n, self.k)
    def put(self, tok, u, after=None):
        """Into the chat."""
        at = len(self.chat)
        if after is not None:
            calls = [i for i, x in enumerate(self.chat) if x['tok'] == after]
            if not calls: pass
            else:
                # In front of the next message of the user, if there is one in the chat.
                there = self.there(); at = next((i for i in range(calls[-1] + 1, len(self.chat)) if self.chat[i]['tok'][0] == 'U' and self.chat[i]['u'] in there), at)
        self.chat.insert(at, dict(tok=tok, file=self.cur, u=u))

    # -- what can happen -----------------------------------------------------
    def say(self, parent='tip'):
        w = self.name('U'); f = self.cur; before = f.tip if parent == 'tip' else parent; u = self.row('user', parent, message=dict(role='user', content=w)); self.put(w, u); f.items.append((u, before, w))
    def reply(self): w = self.name('A'); u = self.row('assistant', message=dict(id='msg_' + w, type='message', role='assistant', model='claude-opus-5-6', content=[dict(type='text', text=w)], usage=dict(input_tokens=1, output_tokens=1))); self.put(w, u)
    def turn(self): self.say(); self.reply()
    def call(self, n=1):
        m = self.name('m')
        for _ in range(int(n)): w = self.name('C'); u = self.row('assistant', message=dict(id='msg_' + m, type='message', role='assistant', model='claude-opus-5-6', content=[dict(type='tool_use', id=tool_id(w), name='Bash', input=dict(command=w))])); self.put(w, u); self.open.append((w, self.cur, u))
    def result(self, which=0, side=''):
        """Of an open call, in the file the agent is in now (Claude: the one of the call)."""
        mine = [c for c in self.open if c[1] is self.cur or side]
        if not mine: return False
        c = mine[int(which) % len(mine)]; self.open.remove(c); w = 'R' + c[0][1:]; self.last = (c[0], w)
        u = self.row('user', message=dict(role='user', content=[dict(type='tool_result', tool_use_id=tool_id(c[0]), content=w)])); self.put(w, u, c[0])
    def again(self, how='row'):
        """The same result once more: as the same line, or under another uuid."""
        rs = [r for r in self.cur.rows if r['type'] == 'user' and isinstance(r['message']['content'], list)]
        if not rs: return False
        r = json.loads(json.dumps(R.choice(rs)))
        if how == 'row': self.cur.rows.append(r)
        else: self.row('user', message=r['message'])
    def error(self): u = self.row('assistant', isApiErrorMessage=True, message=dict(id=str(uuid.UUID(int=R.getrandbits(128), version=4)), type='message', role='assistant', model='<synthetic>', content=[dict(type='text', text='API Error: 400 fake refusal 400')], usage=dict(input_tokens=0, output_tokens=0))); self.put('E', u)
    def rewind(self, back=1):
        """To before the message that is `back` from the end of this conversation, and another said."""
        f = self.cur; mine = [x for x in f.items if x[0] in self.branch(f)]
        if len(mine) < int(back): return False
        u, before, w = mine[-int(back)]; gone = self.under(f, u)
        if 'copied' in no and any(u in self.branch(o) for o in self.files if o is not f): return False
        if any(x['tok'][0] == 'R' and x['u'] in gone and any(y['tok'] == 'C' + x['tok'][1:] and y['u'] not in gone for y in self.chat) for x in self.chat): return False   # the result of a call that stays
        f.items = [x for x in f.items if x[0] not in gone]
        self.open = [c for c in self.open if c[2] not in gone]; self.say(before)
    def clear(self): self.cur = File(str(uuid.uuid4())); self.files.append(self.cur); self.root()
    def go(self, k):
        if int(k) >= len(self.files) or self.files[int(k)] is self.cur: return False
        self.cur = self.files[int(k)]
    def fork(self):
        """/branch: the rows of this conversation, with their uuids, in a new file."""
        old, new = self.cur, File(str(uuid.uuid4())); keep = self.branch(old); new.rows = [dict(r, sessionId=new.id) for r in old.rows if r['uuid'] in keep]; new.tip = old.tip; new.items = [x for x in old.items if x[0] in keep]; self.files.append(new); self.cur = new
        self.open = [(c, new, u) if f is old else (c, f, u) for c, f, u in self.open]
    def compact(self):
        f = self.cur; tip = f.tip; self.row('system', None, subtype='compact_boundary', logicalParentUuid=tip, content='Conversation compacted', compactMetadata=dict(trigger='manual', preTokens=5, postTokens=2)); self.row('user', isCompactSummary=True, isVisibleInTranscriptOnly=True, message=dict(role='user', content='This session is being continued from a previous conversation.')); f.items = []

    def branch(self, f):
        """The uuids from the tip back to the first."""
        by = {r['uuid']: r['parentUuid'] or r.get('logicalParentUuid') for r in f.rows}; out, at = set(), f.tip
        while at: out.add(at); at = by.get(at)
        return out
    def under(self, f, u):
        out = {u}
        for r in f.rows:
            if r['parentUuid'] in out: out.add(r['uuid'])
        return out

    def path(self, f): return rig.file_of(f.id)
    def write(self):
        for f in self.files:
            new = f.rows[f.wrote:]; self.loose |= bool(new) and any(len(o.rows) > o.wrote for o in self.files if o is not f)
            if new: open(self.path(f), 'a').write(''.join(json.dumps(r, separators=(',', ':')) + '\n' for r in new)); f.wrote = len(f.rows)
    def paths(self): return [self.path(f) for f in self.files if f.rows]
    def there(self):
        """What any file has on its present branch: as long as one does, it is in the chat."""
        return set().union(*(self.branch(f) for f in self.files))
    def want(self): there = self.there(); return [x['tok'] for x in self.chat if x['u'] in there]


def tokens(items):
    out = []
    for i in items:
        t = i.get('text') or i.get('content') or ''; t = t if isinstance(t, str) else json.dumps(t)
        if i['kind'] == 'tool_use': out.append(i['input']['command'])
        elif 'API Error' in t: out += ['E'] * t.count('API Error')        # two in a row can be one item
        elif i['kind'] in ('user_message', 'assistant_text', 'tool_result') and re.match(r'^[UARC]\d+\.\d+$', t.strip()): out.append(t.strip())
        elif i['kind'] in ('user_message', 'assistant_text', 'assistant_notice', 'tool_result'): out.append('?' + t[:60])
    return out


import re
def get(id, since=None): return rig.http('GET', '/sessions/%s/conversation%s' % (id, '' if since is None else '?since=%d' % since))[1]


def tell(t):
    """The list of files is in state.db; the engine is down."""
    c = rig.db(); paths = t.paths(); c.execute('update sessions set transcript_path=?, earlier_transcripts=?, user_prompt_count=?, last_event_at=? where id=?', (t.path(t.cur), json.dumps(paths) if len(paths) > 1 else None, 1, int(T0 + t.t), t.id)); c.commit(); c.close()


later = []                                                         # imports that were whole, but not in the order of time
OPS = ['turn', 'turn', 'say', 'reply', 'call.1', 'call.2', 'call.3', 'result.0', 'result.0', 'result.1', 'result.2', 'again.row', 'again.new', 'error', 'error', 'rewind.1', 'rewind.1', 'rewind.2', 'rewind.9'] + ['clear', 'go.0', 'go.1', 'go.2', 'fork', 'compact'] * (not A.plain)
# --no late: nothing is said between a call and its result; errs: no second error in one turn; silent: something is said in each /branch; twice: no result comes twice; copied: no message is taken back that a /branch copied; wild: takes the filter away, so also what Claude would never write: a failure there is no finding by itself


def fits(t, a):
    """What Claude would write next. `wild`: anything."""
    f = t.cur; last = f.rows[-1]; kind = 'root' if last['type'] == 'system' or last.get('isCompactSummary') else 'E' if last.get('isApiErrorMessage') else 'R' if last['type'] == 'user' and isinstance(last['message']['content'], list) else 'U' if last['type'] == 'user' else 'C' if last['message']['content'][0]['type'] == 'tool_use' else 'A'
    open = [c for c in t.open if c[1] is f]
    if getattr(t, 'moved', 0): kind = 'root'                        # it was just gone back to, or copied
    if a[0] in ('say', 'turn', 'rewind'): return True               # the user can, at any time: a call may be open then
    if a[0] == 'result': 
        if 'late' not in no: return bool(open)
        mine = [c for c in t.open if c[1] is t.cur]; c = mine[int(a[1]) % len(mine)][0] if open else None; at = next((i for i, x in enumerate(t.chat) if x['tok'] == c), None); return at is not None and all(x['tok'][0] in 'CR' for x in t.chat[at:] if x['u'] in t.there())
    if a[0] == 'again': return 'twice' not in no
    if kind == 'root': return a[0] in ('clear', 'go') and not t.moved
    if a[0] == 'reply': return kind in 'URA' or kind == 'C' and 'late' not in no
    if a[0] == 'call': return kind in 'URA'
    if a[0] == 'error': return (kind in 'UR' or kind == 'E' and 'errs' not in no) and not open
    if a[0] == 'compact': return kind == 'A' and not open
    return kind in 'AE' or not open                                 # clear, go, fork


def do(t, op):
    a = op.split('.')
    if 'wild' not in no and not fits(t, a): return
    if a[0] == 'clear' and len(t.files) > 2 or a[0] == 'fork' and len(t.files) > 2: return
    if getattr(t, a[0])(*a[1:]) is not False: t.ops.append(op); t.moved = a[0] in ('go', 'fork'); t.silent = a[0] == 'fork' or t.silent and a[0] not in ('say', 'turn', 'rewind')


def same(t, when, live=True):
    got = get(t.id); toks = tokens(got.get('items') or []); want = t.want()
    if toks == want: return got
    if t.loose and sorted(toks) == sorted(want):
        # Files that are read after another keep each its own order; that they are not in turns is for later.
        at = {x: n for n, x in enumerate(toks)}; there = t.there()
        if all(seq == sorted(seq) for f in t.files for seq in [[at[x['tok']] for x in t.chat if x['file'] is f and x['u'] in there and x['tok'] != 'E']]): later.append(1); return got
    lost = [x for x in want if x not in toks]; more = sorted({x for x in toks if x not in want or x != 'E' and toks.count(x) > 1})
    kind = 'lost' if lost else 'more' if more else 'errors' if toks.count('E') != want.count('E') else 'order'
    check(False, 'tree %d %s: %s' % (t.n, when, kind), 'lost %s, more %s\n     got    %s\n     should %s\n     steps  %s' % (lost, more, ' '.join(toks), ' '.join(want), ' '.join(t.ops))); return None


def main():
    rig.start(); rig.stop(); talks = []
    trees = [A.steps.split()] if A.steps else [None] * A.trees
    for n, steps in enumerate(trees):
        t = Talk(n); rig.add(t.id, path=t.path(t.cur), age=39000); t.plan = steps; talks.append(t); t.bad = False; t.follow = None
    rounds = 6 if not A.steps else 1 + sum(s == '|' for s in trees[0])
    rig.start()
    for r in range(rounds):
        hard = R.random() < .4 and r
        if hard: rig.kill()
        for t in talks:
            if A.steps:
                while t.plan and t.plan[0] != '|': do(t, t.plan.pop(0))
                t.plan = t.plan[1:]
            else:
                for _ in range(R.randint(1, 7)): do(t, R.choice(OPS))
            if t.silent and 'silent' not in no: pass
            elif t.silent: do(t, 'say')
            t.ops.append('|'); t.write()
        if not hard: rig.stop()
        for t in talks: tell(t)
        rig.start()
        for t in talks:
            if t.bad: continue
            got = same(t, 'piece %d' % r); t.bad = got is None
    good = [t for t in talks if not t.bad]; live = {t.id: [(i['kind'], i.get('text') or i.get('content')) for i in get(t.id)['items']] for t in good}
    rig.stop(); [os.remove(f) for f in glob.glob(rig.root + '/data/chats.db*')]; rig.start()
    for t in good:
        t.loose = t.loose or len(t.files) > 1; before = len(later); got = same(t, 'imported at once')
        if len(later) > before: continue
        if got: fresh = [(i['kind'], i.get('text') or i.get('content')) for i in got['items']]; joined = lambda items: ''.join('%s %s|' % x if 'API Error' not in str(x[1]) else str(x[1]) for x in items); joined(fresh) == joined(live[t.id]) or check(False, 'tree %d: an import is not as the chat' % t.n, '%s\n  %s' % (live[t.id], fresh))
    log = open(rig.root + '/serve.log', errors='replace').read(); check('panicked' not in log, 'no panic', log[-500:]); print('%d trees, %d rows, %d times whole but not in the order of time' % (len(talks), sum(len(f.rows) for t in talks for f in t.files), len(later)))


try: main()
finally: rig.close(); report('amend %d on %s' % (A.seed, BUILD)); sys.exit(bool(bad))
