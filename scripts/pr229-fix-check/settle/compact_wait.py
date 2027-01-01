#!/usr/bin/env python3
"""/compact, and a message sent while Codex compacts; the engine is killed then (`kill`), in the turn of that message
(`later`), or not at all (`none`).   compact_wait.py <stream|pty> [kill|later|none]"""
from settle_lib import *
t, when = sys.argv[1], (sys.argv[2:] or ['kill'])[0]; r = SlowRig('cw-%s-%s' % (t, when))
try:
    r.start(); id = r.launch('codex', 'Q1 a\nTOOL echo m-1\nSAY end-1', transport=t); r.has(id, 'end-1', 40); r.settled(id); time.sleep(.5)
    print('compact', r.http('POST', '/sessions/%s/compact' % id, {})); time.sleep(1.5)
    r.say(id, 'Q2 b\nTOOL echo m-2\nSLOW 6\nSAY ' + ' '.join('v%d' % i for i in range(30)) + ' end-2'); time.sleep(1); print('sent', shape(r, id))
    if when == 'kill': r.restart()
    r.has(id, 'v5 ', 40); print('in its turn', shape(r, id))
    if when == 'later': r.restart()
    r.has(id, 'end-2', 40); r.settled(id); had = steady(r, id); print('over', had)
    r.end(id); time.sleep(1); had = steady(r, id)
    judge(r, id, had, '%s %s: chat = import' % (t, when)); panics(r); print('%d bad' % len(bad))
finally: r.close()
