#!/usr/bin/env python3
"""kill -9 at many moments of state.db's rewrite. After each: sound, the same sessions and hooks. In the end: planted text gone, done once.
  killstate.py ENGINE HOME KILLS SEED [both]    HOME with a state.db of `fill`; `both`: the index of chats.db is damaged too"""
from statelib import *
def main():
    engine, base, kills, seed, *more = sys.argv[1:]; rng = random.Random(int(seed)); both = 'both' in more
    home = os.path.abspath(base) + '-ks%d' % os.getpid(); env = copy(base, home); tally = {}; bad = []; finished = 0; was = None
    wal = state(home) + '-wal'
    for k in range(int(kills)):
        if was is None or not was['due']:
            fresh('plant(*a)', home); finished += was is not None
            if both: fresh('damage(*a, rng=random.Random(%d))' % k, home, 'search_index', 'leaf', 30, 'random')
            was = fresh('sdigest(*a)', home); chats = fresh('digest(*a)', home) if both else None
        full = size(state(home)); done = logcount(home, DONE); want = ['start', 'temp', 'log', 'logfull', 'end', 'after'][k % 6]; go = rng.random(); e = None; t = time.time(); seen = 0
        # Engine() waits for the health page; the earliest moments come before it.
        if want == 'start':
            out = open(home + '/engine.log', 'ab'); keep = {**os.environ, 'HOME': home, **env, 'RUST_LOG': 'claudemon=info', 'NO_COLOR': '1'}
            p = subprocess.Popen([engine, 'serve', '--hook-port', '0', '--api-port', '0', '--db-path', state(home)], env=keep, stdout=out, stderr=out, cwd=home); time.sleep(go * .12); p.kill(); p.wait(); at = 'start'
        else:
            e = Engine(engine, home, env); at = 'missed'
            if both: threading.Thread(target=lambda: [quiet(lambda: e.search('needle%d' % n)) for n in range(40)]).start()
            while time.time() - t < 30:
                tmp = temp(e); seen = max(seen, tmp); w = size(wal)
                if want == 'temp' and tmp > go * full * .9 and tmp > 1e6: at = want; break
                if want == 'log' and seen > 1e6 and w > go * full * .9 and w > 2e6: at = want; break
                if want == 'logfull' and w > full * .93: time.sleep(go * .05); at = want; break
                if want in ('end', 'after') and logcount(home, DONE) > done: time.sleep(go * (.02 if want == 'end' else .5)); at = want; break
                time.sleep(.0003)
            e.kill()
        tally[at] = tally.get(at, 0) + 1; now = fresh('sdigest(*a)', home); ok = same_rows(was, now)
        if both: d = fresh('digest(*a)', home); ok = ok and not (chats.keys() - d.keys()) and all(d[x] == v for x, v in chats.items())
        if not ok: bad.append((k, at, was, now)); say(BAD=bad[-1])
        was = {**was, 'due': now['due']}; say(kill=k, at=at, due=now['due'], log_mb=size(wal) // 10**6, planted=planted(home), same=ok)
    n0 = logcount(home, DONE); e = Engine(engine, home, env); t = time.time()
    while time.time() - t < 30 and (planted(home) or fresh('sdigest(*a)', home)['due']): time.sleep(.5)
    time.sleep(2); e.stop(); end = fresh('sdigest(*a)', home); z = fresh('unused(*a)', state(home)); n1 = logcount(home, DONE); e = Engine(engine, home, env); time.sleep(6); e.stop()
    say(kills=int(kills), tally=tally, BAD=len(bad), rewrites_done=(finished, n1 - n0), end_same=same_rows(was, end), due=end['due'], planted=planted(home), unused_dirty=z['dirty'], orphans=z['orphans'], again_at_next_start=logcount(home, DONE) - n1, chats=fresh('same(digest(a[0]), a[1])', home, chats) if both else None)
    shutil.rmtree(home)
def quiet(f):
    try: f()
    except Exception: pass
main()
