#!/usr/bin/env python3
"""Another program keeps chats.db locked while the engine starts beside the
records of many agents that are gone.   review_locked.py [agents] [live]"""
import sqlite3
from review_lib import *

n = int((sys.argv + ['12'])[1]); live = 'live' in sys.argv
rig = ReviewRig('review-locked-%d%s' % (n, '-live' if live else ''))
rig.start()
try:
    ids = []
    for i in range(n): ids.append(rig.launch('antigravity', 'SAY heron-%d' % i))
    for i, id in enumerate(ids): rig.has(id, 'heron-%d' % i); rig.settled(id)
    for id in ids: rig.say(id, 'SLOW 300\nSAY never')   # each was at work
    time.sleep(2); before = {id: rig.chat(id) for id in ids}; rig.kill()
    if not live:
        for p in rig.pids('wks-shim') + rig.pids('agy'): 
            try: os.kill(p, signal.SIGKILL)
            except OSError: pass
    t = time.time(); rig.start(); print('start with the file free: %.1f s' % (time.time() - t)); rig.kill()
    if not live:
        for p in rig.pids('wks-shim') + rig.pids('agy'):
            try: os.kill(p, signal.SIGKILL)
            except OSError: pass
    lock = sqlite3.connect(rig.root + '/data/chats.db', isolation_level=None, timeout=30); lock.execute('pragma locking_mode=exclusive'); lock.execute('begin exclusive'); lock.execute('create table held_by_review(x)')   # in WAL mode this keeps readers out too
    try: sqlite3.connect(rig.root + '/data/chats.db', timeout=0.2).execute('select count(*) from chats').fetchone(); print('NOT LOCKED')
    except sqlite3.OperationalError as e: print('another reader is told:', e)
    t = time.time()
    try: rig.start(); up = time.time() - t
    except RuntimeError as e: up = None; print(str(e)[-400:])
    check('serve is up with the file locked', up is not None and up < 15, '%s s, %d agents' % (up and round(up, 1), n))
    if up is not None:
        req = urllib.request.urlopen('http://127.0.0.1:%d/health' % rig.api); print('health says:', req.headers.get('x-workspacer-chats')); print('a chat reads', rig.http('GET', '/sessions/%s/conversation' % ids[0])[0], str(rig.chat(ids[0]))[:200])
        time.sleep(3)
    lock.execute('rollback'); lock.close(); t = time.time()
    if up is None: rig.start()
    ok, took = until(lambda: all(any('heron-%d' % i in str(x) for x in rig.chat(id)) for i, id in enumerate(ids)), 30); check('every chat reads once it is free', ok, '%s s' % took)
    rig.restart(); time.sleep(1); lost = [i for i, id in enumerate(ids) if [x for x in rig.chat(id)][:len(before[id])] != before[id]]
    check('nothing is lost after another restart', not lost, (lost, lost and (rig.chat(ids[lost[0]]), before[ids[lost[0]]])))
finally: rig.close()
print('%d failed' % len(FAILS))
