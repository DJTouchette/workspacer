#!/usr/bin/env python3
"""How long a search takes that looks at the 300 chats used last, and one right after it (that does not).

  look.py ENGINE HOME [--cycles 12] [--agents 0] [--work] [--wait 5.2]
HOME: a folder made by gen.py, already imported and indexed. Needs env.sh (kit).
--agents N: N running stand-ins (Claude, Codex, OpenCode, Pi, Copilot in turn); --work: they answer all the time."""
import argparse, json, sys, time, threading, uuid, os
sys.path.insert(0, os.environ.get('SPEED_KIT', '/tmp/claude-0/s/685939380405/scratchpad/kit/speed'))
from bench import Engine, spread, spawn, LIVE, index_state
p = argparse.ArgumentParser()
p.add_argument('bin'); p.add_argument('home'); p.add_argument('--cycles', type=int, default=12); p.add_argument('--agents', type=int, default=0)
p.add_argument('--work', action='store_true'); p.add_argument('--wait', type=float, default=5.2); p.add_argument('--kinds', default=','.join(LIVE)); p.add_argument('--q', default='needle1500')
a = p.parse_args(); size = os.path.getsize(a.home + '/engine.log') if os.path.exists(a.home + '/engine.log') else 0
e = Engine(a.bin, a.home); on = [True]
def say(**k): print(json.dumps(k, ensure_ascii=False), flush=True)
try:
    t = time.time(); ready = None
    while time.time() - t < 400:
        r = e.search('zzqxv')[2]
        if not r.get('incomplete'): ready = round(time.time() - e.started, 1); break
        time.sleep(1)
    while 'are up to their transcripts' not in open(e.log, errors='replace').read()[size:] and time.time() - t < 400: time.sleep(.5)
    kinds = a.kinds.split(','); ids = [(kinds[n % len(kinds)], str(uuid.uuid4())) for n in range(a.agents)]
    for n, (k, i) in enumerate(ids):
        s, r = spawn(e, k, i, 'live%d starts' % n)
        if s >= 300: say(kind=k, status=s, reply=r)
    time.sleep(4 if ids else 0)
    def talk(i):
        while on[0]:
            if e.get('/sessions/' + i)[1].get('mode') == 'input': e.get('/sessions/%s/message' % i, {'text': 'go on please'})
            time.sleep(.2)
    if a.work: [threading.Thread(target=talk, args=(i,), daemon=True).start() for _, i in ids]
    look, after, inc, cl, ca = [], [], 0, 0, 0; cpu = e.cpu()
    for n in range(a.cycles):
        time.sleep(a.wait)
        c0 = e.cpu(); ms, s, r = e.search(a.q); time.sleep(.3); c1 = e.cpu(); cl += c1 - c0; look.append(ms); inc += bool(r.get('incomplete'))
        for _ in range(3): ms, s, r = e.search(a.q); after.append(ms); inc += bool(r.get('incomplete'))
        ca += e.cpu() - c1
    say(cpu_ms_look=round(cl / a.cycles * 1000), cpu_ms_after=round(ca / a.cycles / 3 * 1000), bin=a.bin.split('/')[-3], ready_s=ready, agents=a.agents, work=a.work, looks=spread(look), after=spread(after), incomplete=inc, hits=len(r['results']), cpu_s=round(e.cpu() - cpu, 2), rss=e.mem()['Rss'])
finally:
    on[0] = False
    for _, i in (ids if 'ids' in globals() else []): e.get('/sessions/%s/signal' % i, {'signal': 'SIGTERM'})
    time.sleep(1); e.stop()
