#!/usr/bin/env python3
"""The real `workspacer serve` gets SIGTERM while it writes a big chats.db anew (debug build): how long, and is a message lost?   COV_BIN=... servestop.py HOME RUNS"""
import sys, threading, sqlite3
from rig import *
import statelib as L
base = sys.argv[1]
for no in range(int(sys.argv[2])):
    rig = Rig('servestop-%d-%d' % (os.getpid(), no))
    try:
        rig.start(); rig.stop()
        for f in os.listdir(rig.root + '/data'):
            if f.startswith(('chats.db', 'state.db')): os.remove(rig.root + '/data/' + f)
        for f in ('chats.db', 'state.db'): shutil.copy(base + '/data/' + f, rig.root + '/data/' + f)
        L.fresh('damage(*a, rng=random.Random(1))', rig.root, 'search_index', 'internal', 30, 'random'); rig.start(wait=120)
        id = rig.launch('copilot', 'SAY begin'); rig.has(id, 'begin', 40); ok, stop = [], threading.Event()
        def search():
            for n in range(40):
                try: rig.http('GET', '/search?q=needle%d' % n)
                except Exception: return
        threading.Thread(target=search, daemon=True).start()
        def talk():
            n = 0
            while not stop.is_set():
                n += 1
                try:
                    if rig.http('POST', '/sessions/%s/message' % id, {'text': 'said%dq%d\nSAY ok' % (no, n)})[0] == 200: ok.append(('said%dq%d\n' % (no, n), time.time()))
                except Exception: pass
                stop.wait(.15)
        t = threading.Thread(target=talk); t.start(); t0 = time.time(); tmp = 0
        class E: p = rig.serve
        while time.time() - t0 < 200 and tmp < 1.5e8: tmp = L.temp(E); time.sleep(.01)
        t1 = time.time(); rig.serve.terminate(); rig.serve.wait(90); took = time.time() - t1; stop.set(); t.join(); rig.ws = None; due = L.fresh('olds(*a)', rig.root); rig.start(wait=120); time.sleep(6)
        have = '\n'.join(b for b, in sqlite3.connect('file:%s/data/chats.db?mode=ro' % rig.root, uri=True).execute("SELECT body FROM items WHERE kind='user_message' AND chat=(SELECT rowid FROM chats WHERE session_id=? AND agent_id='')", (id,)))
        gone = [(m, round(at - t1, 2)) for m, at in ok if m.strip() + '\\n' not in have]
        print(json.dumps(dict(run=no, temp_mb=tmp // 10**6, stop_s=round(took, 1), due_after_stop=due, sent=len(ok), LOST=gone, integrity=L.fresh('integrity(*a)', rig.root)[:1], log=[l[:200] for l in open(rig.root + '/serve.log') if 'not saved' in l or 'shutdown' in l][:4])), flush=True)
    finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
