"""What was said on an older engine around /clear, forks and rewinds, after going forward: in the chat, in search, or only in Claude's own files.
   clear.py OLD [claude|claude-pty|both] [stop|kill]      source kit/env.sh first"""
import sys
from lib import *
old = sys.argv[1]; kinds = ['claude', 'claude-pty'] if len(sys.argv) < 3 or sys.argv[2] == 'both' else [sys.argv[2]]; how = sys.argv[3] if len(sys.argv) > 3 else 'stop'
home = '%s/clear-%s' % (ROOT, old); shutil.rmtree(home, ignore_errors=True); os.makedirs(home); faults = 0


def turn(e, id, s):
    c = code(); text = 'please zu%s now' % c
    st, rep = e.say(id, text) if e.mode(id) not in ('stopped', None) else e.launch(s['kind'], id, text, resume=True)
    if st >= 300: print('   !', st, rep)
    s['codes'].append(c)
    if not e.until(lambda: 'b:' + c in (said(e.items(id)) or []) and e.mode(id) == 'input', 20): print('   ! no answer on', e.v, s['name'], said(e.items(id)))
    time.sleep(.3); return c


def clear(e, id): e.say(id, '/clear'); time.sleep(1.2)


o = Oracle(); e = Engine('head', home)
for kind in kinds:
    for name in ('clear on old', 'clear on old twice', 'clear on head then old', 'begun on old, clear', 'clear on both, stopped between', 'rewind on old'):
        if name == 'rewind on old' and kind == 'claude': continue
        id = str(uuid.uuid4()); o.s[id] = dict(kind=kind, codes=[], gone=[], name=name)
        if name != 'begun on old, clear':
            c = code(); e.launch(kind, id, 'please zu%s now' % c); o.s[id]['codes'].append(c); e.until(lambda: 'b:' + c in (said(e.items(id)) or []), 20); turn(e, id, o.s[id])
            if name in ('clear on head then old', 'clear on both, stopped between'): clear(e, id); turn(e, id, o.s[id])
            if 'stopped' in name: e.end(id)
faults += len(o.check(e, 'on head, before')); time.sleep(11); (e.stop if how == 'stop' else e.kill)()
e = Engine(old, home)
for id, s in o.s.items():
    if not s['codes']: c = code(); e.launch(s['kind'], id, 'please zu%s now' % c); s['codes'].append(c); e.until(lambda: 'b:' + c in (said(e.items(id)) or []), 20)
    turn(e, id, s)
    if 'rewind' in s['name']:
        g = s['codes'][1:]; e.say(id, '/rewind please zu%s now' % g[0]); time.sleep(.5); s['gone'] += g; s['codes'] = s['codes'][:1]; turn(e, id, s); continue
    clear(e, id); turn(e, id, s)
    if 'twice' in s['name']: clear(e, id); turn(e, id, s)
print('   shown on %s:' % old)
for id, s in o.s.items():
    got = said(e.items(id)); print('     %-10s %-32s %s' % (s['kind'], s['name'], 'all' if got == o.want(id) else 'not all: %d of %d' % (len([x for x in o.want(id) if x in (got or [])]), len(o.want(id)))))
(e.stop if how == 'stop' else e.kill)()
e = Engine('head', home); faults += len(o.check(e, 'head again', wait=15)); time.sleep(12); faults += len(o.check(e, 'head again, 12 s later'))
for id, s in o.s.items():
    got = said(e.items(id)); miss = [x for x in o.want(id) if x not in got]
    inc = e.search('zu' + s['codes'][-1]).get('incomplete')
    files = [f for d, _, fs in os.walk(home + '/.claude') for f in fs if any(x[2:] in open(d + '/' + f).read() for x in miss)]
    row = db(home, 'state.db').execute('SELECT transcript_path, earlier_transcripts FROM sessions WHERE id=?', (id,)).fetchone()
    print('     %-10s %-32s %s' % (s['kind'], s['name'], 'whole' if not miss else 'MISSING %s (said on: see order %s); in Claude\'s own %s; row: %s earlier %s; incomplete %s' % (miss, s['codes'], files, os.path.basename(row[0] or ''), row[1], inc)))
for id, s in o.s.items(): turn(e, id, s)
faults += len(o.check(e, 'head goes on'))
e.stop(); kill_all(home); print('FAULTS', old, how, faults)
