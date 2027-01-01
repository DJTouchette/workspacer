#!/usr/bin/env python3
"""Do searches slow down answers and saving?  slowed.py ENGINE HOME [--agents 24] [--seconds 25] [--every 0.5]
N stand-ins answer all the time. In turn without searches, with them, without, with: how long a turn takes (the stand-in's own
pauses are 0.8 s), how long until a sent message is in chats.db, how long /conversation takes, and the engine's CPU time per turn."""
import argparse, json, os, sqlite3, sys, threading, time, uuid
sys.path.insert(0, os.environ.get('SPEED_KIT', '/tmp/claude-0/s/685939380405/scratchpad/kit/speed'))
from bench import Engine, spread, spawn, LIVE, db
p = argparse.ArgumentParser(); p.add_argument('bin'); p.add_argument('home'); p.add_argument('--agents', type=int, default=24); p.add_argument('--seconds', type=float, default=25); p.add_argument('--every', type=float, default=.5); p.add_argument('--rest', type=float, default=1.5)
a = p.parse_args(); at = os.path.getsize(a.home + '/engine.log'); e = Engine(a.bin, a.home); on, lat = [True], {}
try:
    while 'are up to their transcripts' not in open(e.log, errors='replace').read()[at:]: time.sleep(.5)
    ids = [(LIVE[n % len(LIVE)], str(uuid.uuid4())) for n in range(a.agents)]
    for k, i in ids: spawn(e, k, i, 'begin')
    time.sleep(5)
    def note(k, ms): lat.setdefault(k, []).append(ms)
    def talk(i):
        c = db(a.home); n = 0
        while on[0]:
            if e.get('/sessions/' + i)[1].get('mode') != 'input': time.sleep(.05); continue
            n += 1; t = time.time(); had = c.execute("SELECT seq FROM chats WHERE session_id=?", (i,)).fetchone()
            e.get('/sessions/%s/message' % i, {'text': 'turn%d please' % n}); saved = None; time.sleep(.05)
            while on[0] and time.time() - t < 30:
                if saved is None and c.execute("SELECT seq FROM chats WHERE session_id=?", (i,)).fetchone() != had: saved = 1; note('saved', (time.time() - t) * 1000)
                if time.time() - t > .6 and e.get('/sessions/' + i)[1].get('mode') == 'input': note('turn', (time.time() - t) * 1000); break
                time.sleep(.03)
            time.sleep(a.rest)
    def read():
        while on[0]:
            t = time.time(); e.raw('/sessions/%s/conversation?limit=200' % ids[0][1]); note('open', (time.time() - t) * 1000); time.sleep(.1)
    for i in ids: threading.Thread(target=talk, args=(i[1],), daemon=True).start()
    threading.Thread(target=read, daemon=True).start(); time.sleep(5)
    for round_ in range(2):
        for searching in (False, True):
            lat.clear(); inc = 0; cpu = e.cpu(); end = time.time() + a.seconds
            while time.time() < end:
                if searching: ms, s, r = e.search('needle1500'); note('search', ms); inc += bool(r.get('incomplete'))
                time.sleep(a.every)
            print(json.dumps(dict(searching=searching, cpu_s=round(e.cpu() - cpu, 1), load=os.getloadavg()[0], incomplete=inc, **{k: spread(v) for k, v in lat.items()})), flush=True)
finally:
    on[0] = False
    for _, i in ids: e.get('/sessions/%s/signal' % i, {'signal': 'SIGTERM'})
    time.sleep(1); e.stop()
