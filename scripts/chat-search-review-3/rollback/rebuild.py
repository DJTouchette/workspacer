"""`rebuild_due` in state.db: main leaves deleted text in a state.db (made by SQLite 3.46 itself), r3 is killed before or in the middle of writing it anew, main runs on that, then r3 again.
   rebuild.py [MB of state.db, 60] [runs]      source kit/env.sh first"""
import struct, sys, states
from lib import *
mb, runs = int(sys.argv[1]) if len(sys.argv) > 1 else 60, int(sys.argv[2]) if len(sys.argv) > 2 else 3
def by(home): return struct.unpack('>I', open(home + '/data/state.db', 'rb').read(100)[96:])[0]
def due(home): return bool(db(home, 'state.db').execute("SELECT 1 FROM sqlite_master WHERE name='rebuild_due'"))
def rows(home): return {t: db(home, 'state.db').execute('SELECT COUNT(*) FROM ' + t)[0][0] for t in ('sessions', 'events')}
for k in range(runs):
    random.seed(k); home = states.copy(states.BULK, 'rebuild'); names = states.needles(home); e = Engine('main', home); e.stop()
    # A file as an old one: many events, and sessions deleted without blanking them. 3.46 writes it.
    some = [s for s in names][:20]; gone = ['gone%d%s' % (i, code()) for i in range(200)]
    sql = ["INSERT INTO events (session_id, event_type, payload_json, timestamp) VALUES ('%s','PreToolUse','{\"tool\":\"%s\"}', strftime('%%s','now'));" % (some[i % 20], 'x%d ' % i * 2000) for i in range(mb * 1_000_000 // 14000)]
    cols = [r[1] for r in db(home, 'state.db').execute('PRAGMA table_info(events)')]
    if 'timestamp' not in cols: sql = [q.replace('timestamp)', [x for x in cols if 'at' in x or 'time' in x][0] + ')') for q in sql]
    sql += ["INSERT INTO sessions (id,name,project,cwd,worktree_path,state,created_at,last_event_at,provider,first_prompt) VALUES ('%s','n','p','/w','/w','stopped',1,1,'copilot','%s');" % (uuid.uuid4(), g * 8) for g in gone] + ["PRAGMA secure_delete=OFF;", "DELETE FROM sessions WHERE first_prompt LIKE 'gone%';", 'DELETE FROM deleted_sessions;']
    p = [subprocess.run([SQ346, home + '/data/state.db'], input='BEGIN;' + '\n'.join(sql[i:i + 50]).replace('PRAGMA secure_delete=OFF;', '') + '\nCOMMIT;', text=True, capture_output=True).stderr for i in range(0, len(sql), 50)]
    if any(p): print('  sql:', [x for x in p if x][:1])
    def left():
        out = {}
        for f in ('state.db', 'state.db-wal'):
            if os.path.exists(home + '/data/' + f):
                n = len(set(re.findall(rb'gone\d+[a-z]{8}', open(home + '/data/' + f, 'rb').read())))
                if n: out[f] = n
        return out
    was, size = rows(home), os.path.getsize(home + '/data/state.db'); print('run %d: state.db %d MB, header %d, text left %s, %s' % (k, size >> 20, by(home), left(), was), flush=True)
    wait = [0, .05, .15, .3, .6][k % 5]; e = Engine(NEW, home); time.sleep(wait); wal = os.path.getsize(home + '/data/state.db-wal'); e.kill(); print('   r3 killed %.2fs after it was up: -wal %d KB, due %s, left %s' % (wait, wal >> 10, due(home), left()))
    e = Engine('main', home); ok = e.get('/history?limit=5')[0]; c = code(); id = str(uuid.uuid4()); e.launch('copilot', id, 'please zu%s now' % c); time.sleep(3); got = said(e.items(id)); w = e.warnings(); (e.stop if k % 2 else e.kill)()
    print('   main: up in %ss, history %s, a new chat %s, problem %s, warnings %s, due %s, header %d' % (e.ready, ok, got, e.problem, w[-2:], due(home), by(home)))
    e = Engine(NEW, home); t = e.until(lambda: not due(home) and not left(), 40); took = round(time.time() - e.t0, 1); now = rows(home); got = said(e.items(id)); w = e.warnings(); e.stop()
    print('%-5s r3: clean %s after %ss, due %s, left %s, rows %s, main\'s chat %s, sound %s, warnings %s' % ('ok' if t and not left() and now['sessions'] >= was['sessions'] and sound(home, 'state.db') == 'ok' else 'FAIL', t, took, due(home), left(), now, got, sound(home, 'state.db'), w[-2:]), flush=True)
    kill_all(home); shutil.rmtree(home)
