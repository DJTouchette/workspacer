"""Round 1's search_life_lib with two more things: my stand-in of `claude` (bin/claude: CHILD, ASKPERM, /compact), and
`strict`: each match of a marker names the right session, provider, title and item, and none is there twice or too many."""
import sys, glob, subprocess, re, os, sqlite3, urllib.parse
MINE = os.path.dirname(os.path.abspath(__file__))
from handoff_rig import *
import handoff_rig as _h
import search_oracle as o
BAD = []
CLAUDE = MINE + '/bin/claude'
class Rig(_h.Rig):
    def __init__(self, name, **more): super().__init__((os.environ.get('TAG', '') + name), **more)
    def env(self): return dict(super().env(), WKS_CLAUDE_BIN=CLAUDE)
    def connect(self, token=None):
        # No pings and no full queue: a script that is quiet on the bus for a minute is not cut off.
        self.ws = connect('ws://127.0.0.1:%d/bus' % self.port, additional_headers={'Authorization': 'Bearer ' + (token or self.token)}, max_size=None, max_queue=None, ping_interval=None, open_timeout=20, proxy=None)
        self.hello = json.loads(self.ws.recv(timeout=20))
    def outside(self, session, text, *more, wait=60):
        """One turn of Claude's conversation `session`, in a terminal that is not Workspacer's."""
        return subprocess.run([CLAUDE, '--resume', session, *more, '--outside', text], env=self.env(), cwd=self.project, capture_output=True, text=True, timeout=wait, stdin=subprocess.DEVNULL)
def stuck(rig):
    """What the threads of an engine that does not answer wait for."""
    import collections; c = collections.Counter(); d = '/proc/%d/task/' % rig.serve.pid
    for t in os.listdir(d):
        try: c[open(d + t + '/comm').read().strip() + ' ' + open(d + t + '/wchan').read() + ' ' + open(d + t + '/syscall').read().split()[0] + ' ' + open(d + t + '/stat').read().rsplit(')')[1].split()[0]] += 1
        except OSError: pass
    print('STUCK', time.strftime('%H:%M:%S'), rig.serve.pid, os.getloadavg(), *c.most_common(30), sep='\n   ', flush=True)
def find(rig, q):
    try: r = rig.http('GET', '/search?limit=100&q=' + urllib.parse.quote(q))[1]
    except Exception: stuck(rig); raise
    return r['results'], r.get('incomplete')
def fail(m): BAD.append(m); print('FAIL', m, flush=True)
def named(rig, id):
    db = sqlite3.connect('file:%s/data/state.db?mode=ro' % rig.root, uri=True); c = [r[1] for r in db.execute('pragma table_info(sessions)')]
    row = db.execute('select * from sessions where id=?', (id,)).fetchone(); db.close()
    row = dict(zip(c, row)) if row else {}
    return row.get('provider') or 'claude', (row.get('title') or '').strip() or row.get('name')
def strict(rig, phase, m, hits=None, children=True):
    """Every match of `m`: name, provider, item; and as many as messages of its chat say it."""
    hits = find(rig, m)[0] if hits is None else hits; seen, chats = set(), {}
    for h in hits:
        k = (h['session_id'], h.get('agent_id'), h['item'])
        if k in seen: fail('%s: %r twice %s' % (phase, m, k))
        seen.add(k); chat = k[:2]
        if chat not in chats:
            path = '/sessions/%s/%sconversation' % (k[0], 'subagents/%s/' % k[1] if k[1] else '')
            # A subagent's chat has no ids in its answer: its matches are read by `before` their seq + 1, as the apps do.
            got = list(enumerate(rig.http('GET', path)[1].get('items', []))) if k[1] else o.chat_items(rig, path)
            chats[chat] = {n: o.text_of(i) for n, i in got if i['kind'] in o.SAID and not i.get('notice')}
            want = named(rig, k[0])
            if (h.get('provider'), h.get('title')) != want: fail('%s: %r named %s, not %s' % (phase, m, (h.get('provider'), h.get('title')), want))
        if k[1]:
            at = rig.http('GET', '/sessions/%s/subagents/%s/conversation?before=%d&limit=1' % (k[0], k[1], h['seq'] + 1))[1].get('items') or [{'kind': 'none'}]
            if o.fold(m) not in o.fold(o.text_of(at[-1])): fail('%s: %r of subagent %s opens at %s' % (phase, m, k[1], str(at[-1])[:100]))
        elif o.fold(m) not in o.fold(chats[chat].get(k[2], '')): fail('%s: %r item %s of %s says %r' % (phase, m, k[2], chat, chats[chat].get(k[2], 'NO SUCH ITEM')[:80]))
    for chat, items in chats.items():
        n = sum(o.fold(m) in o.fold(t) for t in items.values()); have = sum(k[:2] == chat for k in seen)
        said = [t for t in items.values() if o.fold(m) in o.fold(t)]
        if len(said) != len(set(said)): fail('%s: %r the chat itself has a message twice: %s' % (phase, m, said))
        if have != min(3, n): fail('%s: %r %d matches for %d messages of %s' % (phase, m, have, n, chat))
    return hits
def see(rig, phase, ids, must=(), never=(), n=25, agent=None):
    """Markers first (reading a chat brings it up), then the oracle over every chat."""
    for m, id in must:
        t = time.time(); first = None
        while True:
            hits, inc = find(rig, m)
            ok = any(h['session_id'] == id and (agent is None or bool(h.get('agent_id')) == agent) for h in hits)
            if first is None: first = (ok, inc)
            if ok or time.time() - t > 12: break
            time.sleep(.4)
        if not ok or not first[0]:
            silent = not first[1]
            line = '%s: %r %s (first incomplete=%s, now=%s)' % (phase, m, 'NEVER FOUND' if not ok else 'found only after %.1fs%s' % (time.time() - t, ' SILENT' if silent else ''), first[1], inc)
            print(('FAIL ' if not ok or silent else 'late ') + line, flush=True); BAD.append(line) if not ok or silent else None
        strict(rig, phase, m, hits)
    for m, id in never:
        hits, _ = find(rig, m)
        bad = [h for h in hits if id in (None, h['session_id'])]
        if bad: fail('%s: %r MUST NOT: %s' % (phase, m, bad[:2]))
    known = o.chats(rig, ids)
    bad = o.audit(rig, known, o.sampled(known, n))
    BAD.extend(phase + ' ' + b for b in bad)
    print('%-4s %-34s %d chats %d said, %d markers, %d queries' % ('FAIL' if bad else 'ok', phase, len(known), sum(map(len, known.values())), len(must) + len(never), n), flush=True)
    for b in bad[:6]: print('     ', b, flush=True)
    return known
def over(rig):
    print('TOTAL BAD', len(BAD), flush=True); rig.close()
    if not BAD and not os.environ.get('KEEP'): shutil.rmtree(rig.root, ignore_errors=True)
