#!/usr/bin/env python3
"""SIGTERM at many moments of the rewrite of chats.db while 5 agents are talked to: how long does the stop take, is a message lost, does it ever end?
  stoprewrite.py ENGINE HOME STOPS SEED [kill]     HOME: big, indexed by ENGINE. `kill`: kill -9 1 s after the SIGTERM"""
import uuid, collections
from statelib import *
engine, base, stops, seed, *more = sys.argv[1:]; rng = random.Random(int(seed)); home = os.path.abspath(base) + '-st%d' % os.getpid(); env = copy(base, home)
before = fresh('digest(*a)', home); full = size(home + '/data/chats.db'); wal = home + '/data/chats.db-wal'; lost = []; took = []; done = 0; DONE2 = 'wrote the saved chats anew'; SAID = 'the engine stops with something of its chats not saved'
def quiet2(e, n):
    try: e.search('needle%d' % n)
    except Exception: pass
phases = ['temp', 'temp', 'temp', 'late temp', 'log', 'log full', 'after', 'temp', 'log', 'log full']
fresh('damage(*a, rng=random.Random(1))', home, 'search_index', 'internal', 30, 'random')
for k in range(int(stops)):
    if k and not fresh('olds(*a)', home): fresh('damage(*a, rng=random.Random(%d))' % k, home, 'search_index', 'internal', 30, 'random'); done += 1
    e = Engine(engine, home, env); stop = threading.Event(); ok = collections.defaultdict(list); agents = [(p, str(uuid.uuid4())) for p in bench.LIVE]
    for p, s in agents: bench.spawn(e, p, s, 'starts')
    threading.Thread(target=lambda: [quiet2(e, n) for n in range(60)], daemon=True).start()
    def talk():
        n = 0
        while not stop.is_set():
            n += 1
            for p, s in agents:
                try:
                    if e.get('/sessions/' + s)[1].get('mode') == 'input':
                        m = 'said%dk%dn%d' % (k, n, agents.index((p, s))); r = e.get('/sessions/%s/message' % s, {'text': m + ' please'})
                        if r[0] == 200: ok[s].append((m, time.time()))
                except Exception: pass
            stop.wait(.05)
    th = threading.Thread(target=talk); th.start(); want = phases[k % len(phases)]; go = rng.random(); t = time.time(); seen = 0; at = 'never'; said = logcount(home, SAID); fin = logcount(home, DONE2)
    while time.time() - t < 120:
        tmp = temp(e); w = size(wal); tmp = tmp if tmp > 2e7 else 0; seen = max(seen, tmp)
        if want == 'temp' and tmp > (.05 + go * .7) * full: at = want; break
        if want == 'late temp' and tmp > .93 * full: at = want; break
        if want == 'log' and seen and w > (.05 + go * .7) * full: at = want; break
        if want == 'log full' and w > .9 * full: at = want; break
        if want == 'after' and seen and not tmp: time.sleep(go * .6); at = want; break
        time.sleep(.002)
    time.sleep(.3 if want == 'temp' else 0); t1 = time.time()
    if more: e.p.terminate(); time.sleep(1); e.kill(); s = 'killed'
    else: s = round(e.stop(), 1)
    stop.set(); th.join(); after = logcount(home, DONE2) - fin
    e = Engine(engine, home, env); time.sleep(5); c = {}
    have = fresh("{s: '\\n'.join(b for b, in db(a[0]).execute(\"SELECT body FROM items i JOIN chats c ON c.rowid=i.chat WHERE session_id=? AND kind='user_message'\", (s,))) for s in a[1]}", home, [x for _, x in agents])
    gone = [(p, m, round(at_ - t1, 2)) for p, s in agents for m, at_ in ok[s] if m + ' ' not in have[s]]; lost += gone; took.append(s)
    for p, x in agents: e.get('/sessions/%s/signal' % x, {'signal': 'SIGTERM'})
    e.stop(); sound = fresh('integrity(*a)', home); d = fresh('digest(*a)', home)
    say(stop=k, at=at, temp_mb=seen // 10**6, log_mb=w // 10**6, stop_s=s, finished_anyway=after, said_not_saved=logcount(home, SAID) - said, sent=sum(map(len, ok.values())), LOST=gone, still_due=fresh('olds(*a)', home), integrity=sound if 'never used' not in str(sound) else 'pages of nobody', chats=same(before, {k: v for k, v in d.items() if k in before}))
e = Engine(engine, home, env); w = fresh('settled(a[0], 90)', home); time.sleep(3); n = [found(e, 'needle%d' % i)['hits'] for i in (1, 50, 100)]; e.stop()
say(stops=int(stops), LOST=len(lost), slowest_stop=max([x for x in took if x != 'killed'] or [0]), finished_runs=done, left_alone=w, integrity=fresh('integrity(*a)', home), found=n, unused=fresh('unused(*a)', home + '/data/chats.db')['dirty']); shutil.rmtree(home)
