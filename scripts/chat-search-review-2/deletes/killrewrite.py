#!/usr/bin/env python3
"""kill -9 while a damaged index is made anew: in the indexing, in the VACUUM (its temp file, then the log), in the DROP and the
checkpoint after it. After each start: sound, every chat and item as before, deleted ones gone, everything found.
  killrewrite.py ENGINE HOME KILLS [SEED]    (EARLY=1: all of them in the indexing)  HOME: indexed, from gen_cjk.py saved"""
import subprocess
from breaklib import *
def fresh(expr, *args):
    """Read the database in a process of its own: one that had the file open before an engine emptied or removed the log
    has an old map of it, and then says 'malformed' of a sound file."""
    return eval(subprocess.run([sys.executable, '-c', 'import sys;from breaklib import *;a=eval(sys.argv[1]);print(repr(%s))' % expr, repr(args)], capture_output=True, text=True, check=True).stdout)

def phase(e, home, wal0):
    """What it does now, seen from outside: no connection of ours is open."""
    try:
        for fd in os.listdir('/proc/%d/fd' % e.p.pid):
            p = '/proc/%d/fd/%s' % (e.p.pid, fd)
            try: to = os.readlink(p)
            except OSError: continue
            if '(deleted)' in to and '/data/' not in to:
                size = os.stat(p).st_size
                if size > 1_000_000: return 'vacuum', size
    except OSError: pass
    return 'other', 0

def main():
    engine, base, kills = sys.argv[1:4]; rng = random.Random(int(sys.argv[4]) if len(sys.argv) > 4 else 1); random.seed(rng.random())
    home = os.path.abspath(base) + '-kill%d' % os.getpid(); env = copy(base, home)
    ns = list(range(250))
    ns = [n for n in ns if n < 250]; gone, tally = set(), {}; sids = set()
    spoilt = False
    wal = home + '/data/chats.db-wal'
    wsize = lambda: os.path.getsize(wal) if os.path.exists(wal) else 0
    for k in range(int(kills)):
        if not fresh('olds(*a)', home):      # the last rewrite came to its end: a new one
            fresh('damage(*a[:5], random.Random(a[5]))', home, 'search_index', rng.choice(['leaf', 'internal']), 30, rng.choice(['zero', 'random']), rng.random()); spoilt = True
        before = fresh('digest(*a)', home)
        at_log = os.path.getsize(home + '/engine.log') if os.path.exists(home + '/engine.log') else 0; e = Engine(engine, home, env); t0 = time.time(); sid = None
        if k % 3 == 0:          # one is deleted first
            n = rng.choice([n for n in ns if n not in gone]); sid = fresh('sid_of(*a)', home, n); r = e.get('/sessions/%s/forget' % sid, {})
            if r[0] == 200: gone.add(n); sids.add(sid)
        if k % 3 == 0 or spoilt:
            def ask():
                for n in rng.sample(ns, 80):
                    try: e.search('needle%d' % n)
                    except Exception: return
            threading.Thread(target=ask).start(); spoilt = False
        want = 'indexing' if os.environ.get('EARLY') else ['indexing', 'temp file', 'log grows', 'log full', 'end', 'after'][k % 6]; seen = 0
        if want == 'indexing':   # within 1.2 s of the moment it is found damaged and a new one begun
            log = lambda: open(home + '/engine.log', errors='replace').read()[at_log:]
            while 'made anew' not in log() and time.time() - t0 < 30: time.sleep(.001)
            time.sleep(rng.uniform(0, 1.2)); at = 'indexing'
        else:
            at = None
            while time.time() - t0 < 40:
                what, size = phase(e, home, 0)
                if what == 'vacuum':
                    seen = max(seen, size)
                    if want == 'temp file' and size > rng.uniform(.02, .9) * os.path.getsize(home + '/data/chats.db'): at = want; break
                    if want == 'log grows' and wsize() > rng.uniform(.1, .8) * size and wsize() > 12e6: at = want; break
                    if want == 'log full' and size > 1e8 and wsize() > .97 * size: at = want; break
                elif seen:
                    if want in ('end', 'after'): time.sleep(rng.uniform(0, .05) if want == 'end' else rng.uniform(.05, .6)); at = want
                    else: at = 'missed ' + want
                    break
                time.sleep(.0005)
        w = wsize(); e.kill(); tally[at] = tally.get(at, 0) + 1
        ok, o, dig = fresh('[integrity(*a), olds(*a), digest(*a)]', home)
        keep = {a: v for a, v in before.items() if a[0] not in sids}
        then = {a: v for a, v in dig.items() if a[0] not in sids}
        say(kill=k, at=at, after_s=round(time.time() - t0, 2), temp_mb=seen // 1_000_000, log_mb=w // 1_000_000, tables=o, integrity=ok if ok != ['ok'] else 'ok', kept=same(keep, then))
        if k % 3 == 2:          # let one come to its end and look at everything
            e = Engine(engine, home, env); first = needles(e, rng.sample(ns, 25) , gone); done = fresh('settled(*a)', home); time.sleep(3); last = needles(e, ns, gone)
            left = scan(home, {('chat', g) for g in gone}); e.stop(); z = fresh('unused(*a)', home + '/data/chats.db')
            say(started=True, at_once=first, settled_s=done, **last, kept=same(then, fresh('digest(*a)', home)), integrity=fresh('integrity(*a)', home), refs=fresh('refs(*a)', home), left=left or 'clean', unused=z if z['dirty'] or z['orphans'] else 'all 0', wal=wsize(), log=logged(home, 2))
    say(tally=tally); shutil.rmtree(home)
main()
