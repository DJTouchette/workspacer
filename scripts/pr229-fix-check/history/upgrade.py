#!/usr/bin/env python3
"""A turn that one build of the engine begins and another ends; the agent lives on.   upgrade.py <stream|pty> <old|c27|d86> <case> [new build]
in: begun on it, killed in the turn, the new one up.  back: then, still in the turn, back to it, and to the new one at rest.
back-in: all three in the turn.  rest: killed at rest after untold calls; then a turn with a kill.  fork: a fork made in a turn on it, then the new one
behind: the new one kills in a turn, the older one hears the end and two turns more, then the new one"""
from hist_lib import *
t, was, case = sys.argv[1:4]; new = (sys.argv[4:] or [os.path.basename(rig_module.BIN)])[0]; r = HistRig('up-%s-%s' % (was, case), t); FO = 'CALL view_image {"path": "/m-fo-%d.png"}\n'
def to(b): r.kill(); r.switch(b); r.start(); print('now', b, show(plain(whole(r, id)), 30), flush=True)
def cursor(): 
    import sqlite3
    try: d = sqlite3.connect('file:%s/data/chats.db?mode=ro' % r.root, uri=True); print('   cursors', [c for c, in d.execute('select cursor from chats')])
    except Exception as e: print('   cursors', e)
joined = lambda q: 'Q%d b\nTOOL echo m-%d1\nWAIT 4\n%sTOOL echo m-%d2\nWAIT 4\n%sSLOW 2\nSAY a b c end-%d' % (q, q, FO % (q * 10 + 1), q, FO % (q * 10 + 2), q)
def over(e): r.has(id, e, 40) or check('the turn ends', '      no ' + e); r.settled(id); time.sleep(.6)
try:
    r.switch(was); r.start(); id = r.first(); r.turn(id, 'Q9 z\n%sTOOL echo m-9\nSAY end-9' % (FO % 9), 'end-9'); f = None
    if case == 'rest': time.sleep(.5); cursor(); to(new); time.sleep(1)
    elif case == 'fork':
        r.say(id, joined(2)); time.sleep(2); f = r.bus('launch.fork', {'sessionId': id})['sessionId']; time.sleep(2); over('end-2'); cursor(); to(new); time.sleep(1); cursor()
        r.say(f, joined(5)); time.sleep(1.5); r.restart(); r.has(f, 'end-5', 30); r.settled(f); print('fork', show(plain(whole(r, f)), 30))
    else:
        r.say(id, joined(2)); time.sleep(1.5); cursor()
        if case == 'behind': to(new); to(was); over('end-2'); r.turn(id, 'Q6 b\n%sSAY end-6' % (FO % 6), 'end-6'); r.turn(id, 'Q7 b\nSAY end-7', 'end-7'); to(new)
        if case == 'in': to(new); over('end-2')
        if case == 'back': to(new); time.sleep(.5); to(was); over('end-2'); cursor(); to(new)
        if case == 'back-in': to(new); time.sleep(.5); to(was); time.sleep(.5); to(new); over('end-2')
    time.sleep(1); cursor(); r.say(id, joined(3)); time.sleep(1.5); r.restart(); over('end-3'); print(show(plain(whole(r, id)), 30)); cursor()
    judge(r, [id] + [f] * bool(f), ' '.join(sys.argv[1:])); print('import', show(plain(whole(r, id)), 30)); done(r)
finally: r.close()
