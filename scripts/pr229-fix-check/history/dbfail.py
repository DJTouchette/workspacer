#!/usr/bin/env python3
"""chats.db cannot be written, or is gone, around a restart in a turn.   dbfail.py <stream|pty> <case>
lock: locked by another program in the turn, let go before its end | lock-kill: and the engine is killed and started meanwhile |
lock-rest: locked until after the turn | delete: removed in the turn, then a kill | delete-rest: removed in it, a kill at rest | full: no room (ro dir)"""
from hist_lib import *
import sqlite3
t, case = sys.argv[1:3]; r = HistRig('db-' + case, t); FO = 'CALL view_image {"path": "/m-fo-%d.png"}\n'; db = r.root + '/data/chats.db'
def lock(): d = sqlite3.connect(db, timeout=20, isolation_level=None, check_same_thread=False); d.execute('BEGIN IMMEDIATE'); return d
def over(e): r.has(id, e, 40) or check('the turn ends', '      no ' + e); r.settled(id); time.sleep(.6); print(show(plain(whole(r, id)), 30), flush=True)
def up():
    s = time.time(); r.restart(); print('up after %.1f s' % (time.time() - s), flush=True)
try:
    r.start(); id = r.first(); r.turn(id, 'Q9 z\nSAY end-9', 'end-9'); r.say(id, 'Q2 b\nTOOL echo m-21\nWAIT 6\n%sTOOL echo m-22\nWAIT 5\n%sSLOW 2\nSAY a b c end-2' % (FO % 1, FO % 2)); time.sleep(1.5)
    if case == 'lock': d = lock(); time.sleep(5); d.rollback(); d.close(); r.restart(); over('end-2')
    if case == 'lock-kill': d = lock(); up(); time.sleep(1); print(show(plain(whole(r, id)), 30)); d.rollback(); d.close(); over('end-2')
    if case == 'lock-rest': d = lock(); up(); over('end-2'); d.rollback(); d.close(); time.sleep(3)
    if case.startswith('delete'):
        for f in glob.glob(db + '*'): os.remove(f)
        if case == 'delete': r.restart(); over('end-2')
        else: over('end-2'); r.restart(); time.sleep(3); over('end-2')
    r.say(id, 'Q3 b\nTOOL echo m-31\nWAIT 3\n%sTOOL echo m-32\nSAY end-3' % (FO % 3)); time.sleep(1.2); r.restart(); over('end-3')
    judge(r, [id], ' '.join(sys.argv[1:])); print('import', show(plain(whole(r, id)), 30)); done(r)
    os.system("grep -i 'warn\\|error' %s/serve.log | grep -i chat | cut -c1-250 | sort | uniq -c | head" % r.root)
finally: r.close()
