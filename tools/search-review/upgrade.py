#!/usr/bin/env python3
"""The first start after an update: every chat is imported and indexed while the
app is used.  upgrade.py BIN HOME [LIMIT_S]   HOME from `gen.py files`; it is changed.
`kill` as a 4th argument: kill -9 ten times, KILL_S seconds after each start."""
import os, sqlite3, sys, time, uuid
from bench import Engine, db, index_state, sizes, spread, spawn
from faults import say, found, check, logged

binary, home = sys.argv[1], os.path.abspath(sys.argv[2])
limit = int(sys.argv[3]) if len(sys.argv) > 3 else 170
kills = len(sys.argv) > 4
c = sqlite3.connect(home + '/data/state.db')
c.execute('PRAGMA secure_delete=ON')
for sid, path in c.execute('SELECT id, transcript_path FROM sessions').fetchall():
    kind = '/.claude/' if '/.claude/' in path else '/.codex/'
    c.execute('UPDATE sessions SET transcript_path=? WHERE id=?', (home + kind + path.split(kind, 1)[1], sid))
c.commit()
total = c.execute('SELECT COUNT(*) FROM sessions').fetchone()[0]
last = c.execute('SELECT id FROM sessions ORDER BY last_event_at DESC LIMIT 1').fetchone()[0]
c.close()
e = Engine(binary, home)
t0, peak, n, imported, lat = time.time(), 0, 0, None, {k: [] for k in ('health', 'history', 'open', 'search', 'send')}
live, n_kill, next_kill = str(uuid.uuid4()), 0, time.time() + float(os.environ.get('KILL_S', 1))
spawn(e, 'opencode', live, 'live')
chats = 0
while time.time() - t0 < limit:
    if kills and time.time() > next_kill and n_kill < 10:
        e.kill()
        n_kill += 1
        e = Engine(binary, home)
        next_kill = time.time() + float(os.environ.get('KILL_S', 1))
    peak = max(peak, e.mem()['Anonymous'])
    for name, path in (('health', '/health'), ('history', '/history?limit=50'), ('open', '/sessions/%s/conversation?limit=200' % last), ('search', '/search?q=session')):
        if name == 'search' and n % 5:
            continue
        t = time.time()
        e.raw(path)
        lat[name].append((time.time() - t) * 1000)
    if not kills and n % 20 == 0:
        t = time.time()
        e.get('/sessions/%s/message' % live, {'text': 'still there?'})
        lat['send'].append((time.time() - t) * 1000)
    n += 1
    if n % 10 == 0:
        chats = db(home).execute("SELECT COUNT(DISTINCT session_id) FROM chats").fetchone()[0]
        state = index_state(home)
        if not imported and chats >= total:
            imported = round(time.time() - t0, 1)
            say(all_imported_s=imported, index=state, mem=e.mem(), cpu_s=e.cpu())
        if imported and ('error' in state or state['behind'] <= 1) and not (kills and n_kill < 10):
            break
    time.sleep(.05)
say(done_s=round(time.time() - t0, 1), chats=chats, sessions=total, kills=n_kill, peak_anon_mb=peak, cpu_s=e.cpu(), written_mb=round(e.written() / 1e6), index=index_state(home), **{k: spread(v) for k, v in lat.items()})
say(search=[found(e, 'needle%d' % k) for k in (3, 700, 1999)], log=logged(home), sizes=sizes(home))
e.stop()
say(**check(home))
