#!/usr/bin/env python3
"""A fork of a session made while it is in a turn. With `joined` the engine was killed in that turn before.
   midfork.py <stream|pty> [joined] [at: at the message of that turn] [next: a turn in the fork] [nextjoin: one with a kill in it]
   [ended: the source was ended in that turn, and is forked then] [idle: the fork is stopped and resumed, without a turn] [twice: the fork is forked]
   [kill: the engine is killed once, the fork has no turn] [stopres: the fork is only stopped and resumed] [early: forked right behind the first call]"""
from hist_lib import *
t = sys.argv[1]; joined, at = 'joined' in sys.argv, 'at' in sys.argv; r = HistRig('midfork' + '-'.join(sys.argv[2:]), t); END = ' '.join('v%d' % i for i in range(30)) + ' end-2'
try:
    r.start(); id = r.first(); early = 'early' in sys.argv; r.say(id, 'Q2 b\nTOOL echo m-2\n%sSAY between' % ('WAIT 6\n' if early else '') + '\nTOOL echo m-3\nSLOW 14\nSAY ' + END); r.has(id, 'v3 ', 30) if not early else time.sleep(1.5)
    if joined: r.restart(); time.sleep(1)
    if 'ended' in sys.argv: r.end(id); time.sleep(1)
    f = r.bus('launch.fork', dict({'sessionId': id}, **({'atMessageId': r.mid(id, 'Q2')} if at else {})))['sessionId']; time.sleep(2)
    print('source', show(plain(whole(r, id)))); print('fork  ', show(plain(whole(r, f))))
    if 'ended' not in sys.argv: r.has(id, 'end-2', 30)
    r.settled(id); r.settled(f); time.sleep(.5); print('fork  ', show(plain(whole(r, f))))
    if 'twice' in sys.argv: f = r.bus('launch.fork', {'sessionId': f})['sessionId']; time.sleep(2); r.settled(f)
    if 'idle' in sys.argv: r.restart(); time.sleep(2); r.end(f); time.sleep(1); r.resume(f); print('fork  ', show(plain(whole(r, f))))
    if 'stopres' in sys.argv: r.end(f); time.sleep(1); r.resume(f); print('fork  ', show(plain(whole(r, f))))
    if 'kill' in sys.argv: r.restart(); time.sleep(3); print('fork  ', show(plain(whole(r, f))))
    if 'next' in sys.argv: r.turn(f, 'Q3 c\nTOOL echo m-4\nSAY end-3', 'end-3'); print('fork  ', show(plain(whole(r, f))))
    if 'nextjoin' in sys.argv: r.say(f, 'Q3 c\nTOOL echo m-4\nWAIT 3\nTOOL echo m-5\nSAY end-3'); time.sleep(1.5); r.restart(); r.has(f, 'end-3'); r.settled(f); print('fork  ', show(plain(whole(r, f))))
    w = judge(r, [id, f], ' '.join(sys.argv[1:])); print('import', show(plain(whole(r, f)))); done(r)
finally: r.close()
