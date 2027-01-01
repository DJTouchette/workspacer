#!/usr/bin/env python3
"""The header and the note: state.db new, empty, damaged, killed with a log, kept by another reader; kills in the first ms of the first start after main.
  late.py ENGINE HOME OLD [CASE ...]    HOME with saved chats; OLD: main's engine"""
from statelib import *
def start(engine, home, env, secs=8):
    try: e = Engine(engine, home, env)
    except SystemExit as x: return 'does not start: ' + str(x)[-160:].replace('\n', ' ')
    time.sleep(secs); health = e.raw('/health')[0]; n = len(e.get('/history?limit=50')[1].get('sessions', [])); e.stop(); return dict(health=health, history=n, rebuilt=logcount(home, DONE), log=[l[:170] for l in logged(home, 3)])
def main():
    engine, base, old, *cases = sys.argv[1:]
    for case in cases or ['new', 'empty', 'garbage', 'short', 'header', 'table', 'log', 'logreader', 'early']:
        home = os.path.abspath(base) + '-late%d' % os.getpid(); env = copy(base, home); p = state(home); out = {}
        if case == 'new': os.remove(p)
        if case == 'empty': open(p, 'w').close()
        if case == 'garbage': open(p, 'wb').write(random.randbytes(90000))
        if case == 'short': open(p, 'wb').write(b'SQLite format 3\0' + b'\0' * 40)
        if case == 'header': plant(home); f = open(p, 'r+b'); f.seek(96); f.write(b'\0\0\0\0'); f.close()
        if case == 'table':     # a damaged page of events, and the note
            plant(home); c = sqlite3.connect(p); pg = c.execute("SELECT pageno FROM dbstat WHERE name='events' AND pagetype='leaf' LIMIT 1 OFFSET 3").fetchone()[0]; c.close()
            f = open(p, 'r+b'); f.seek((pg - 1) * 4096); f.write(random.randbytes(4096)); f.close()
        if case in ('log', 'logreader'):    # r3 wrote it, then main wrote and was killed: what it did is in the log only
            out['first'] = start(engine, home, env); plant(home, None); o = Engine(old, home, env); time.sleep(2)
            hold = None
            if case == 'logreader': hold = sqlite3.connect('file:%s?mode=ro' % p, uri=True, isolation_level=None); hold.execute('BEGIN'); hold.execute('SELECT COUNT(*) FROM sessions').fetchone()
            ids = [r[0] for r in db(home).execute("SELECT session_id FROM chats WHERE agent_id='' LIMIT 8")]; [o.get('/sessions/%s/forget' % s, {}) for s in ids]; o.kill()
            out['in file'], out['in log'] = version(p), size(p + '-wal')
            if hold: e = Engine(engine, home, env); time.sleep(6); out['while it reads'] = planted(home); hold.execute('COMMIT'); hold.close(); time.sleep(4); out['after it'] = planted(home); e.stop(); out['stopped'] = planted(home)
        if case == 'early':
            # main has the file; killed in the first ms of the new version's first start, 40 times from a new copy
            left = 0; seen = {}
            for k in range(40):
                copy(base, home); plant(home); keep = {**os.environ, 'HOME': home, **env}
                q = subprocess.Popen([engine, 'serve', '--hook-port', '0', '--api-port', '0', '--db-path', p], env=keep, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, cwd=home); time.sleep(.002 + k * .0012); q.kill(); q.wait()
                v = version(p); start(engine, home, env, 3); x = planted(home); seen[v] = seen.get(v, 0) + 1
                if x: left += 1; out.setdefault('left', []).append((k, v, x))
            out.update(text_left='%d of 40' % left, header_when_killed=seen)
        out['starts'] = [start(engine, home, env) for _ in range(2)] if case != 'early' else None
        out['planted'] = planted(home)
        try: out['state'] = sdigest(home)
        except sqlite3.DatabaseError as x: out['state'] = str(x)
        say(case=case, **out); shutil.rmtree(home)
main()
