#!/usr/bin/env python3
"""kill -9 in the VACUUM, then read chats.db at once with another sqlite, again and again for 3 s: is it sound all the time?
  readafter.py ENGINE HOME KILLS SEED"""
import subprocess
from breaklib import *
def look(home):
    out = []
    for sql in ("SELECT COUNT(*) FROM sqlite_master", "SELECT name FROM sqlite_master WHERE type='table' AND name LIKE 'search%'", 'SELECT COUNT(*) FROM chats', 'PRAGMA quick_check(1)'):
        c = sqlite3.connect('file:%s/data/chats.db?mode=ro' % home, uri=True, timeout=30)
        try: r = c.execute(sql).fetchall(); out.append('ok' if 'quick' not in sql else str(r)[:60])
        except sqlite3.DatabaseError as x: out.append('%s %s' % (x, getattr(x, 'sqlite_errorname', '')))
        finally: c.close()
    return out
def main():
    engine, base, kills, seed = sys.argv[1:]; rng = random.Random(int(seed)); home = os.path.abspath(base) + '-ra%d' % os.getpid(); env = copy(base, home)
    wal = home + '/data/chats.db-wal'; size = lambda p: os.path.getsize(p) if os.path.exists(p) else 0
    for k in range(int(kills)):
        if not olds(home): damage(home, 'search_index', 'leaf', 60, 'random', rng)
        e = Engine(engine, home, env); t = time.time(); seen = 0; go = rng.uniform(0, 1); which = rng.choice(['temp', 'wal', 'end']); full = size(home + '/data/chats.db')
        for n in range(60): 
            e.search('needle%d' % n)
            if olds(home): break
        while time.time() - t < 40:
            tmp = 0
            for fd in os.listdir('/proc/%d/fd' % e.p.pid):
                p = '/proc/%d/fd/%s' % (e.p.pid, fd)
                try: tmp = max(tmp, os.stat(p).st_size if '(deleted)' in os.readlink(p) else 0)
                except OSError: pass
            seen = max(seen, tmp)
            if which == 'temp' and tmp > go * full * .9 and tmp: break
            if which == 'wal' and seen > full * .8 and size(wal) > go * full * .9: break
            if seen > 1e6 and not tmp: time.sleep(go * .2); break
            time.sleep(.0005)
        w = size(wal); e.kill(); t1 = time.time(); got = []
        while time.time() - t1 < 2.5:
            r = look(home); r = 'ok' if r[:3] == ['ok'] * 3 and ('ok' in r[3] or 'never used' in r[3]) else r
            if not got or got[-1][1] != r: got.append((round(time.time() - t1, 2), r))
            if r == 'ok' and time.time() - t1 > 1 and len(got) == 1: break
            time.sleep(.05)
        say(kill=k, which=which, tmp_mb=tmp // 1_000_000, wal_mb=w // 1_000_000, reads=got if got != [(got[0][0], 'ok')] else 'ok')
    shutil.rmtree(home)
main()
