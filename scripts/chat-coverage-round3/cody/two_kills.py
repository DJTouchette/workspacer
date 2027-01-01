#!/usr/bin/env python3
"""The engine is killed twice in one turn: after its first call, and in the middle of the answer that
follows a call only the rollout has.   two_kills.py <stream|pty> [image|bad|patch] [once: only the 2nd kill | first: only the 1st]"""
from cody_lib import *
t = sys.argv[1]; what = (sys.argv[2:] or ['image'])[0]; once = 'once' in sys.argv; first = 'first' in sys.argv
r = CodyRig('twokills-%s-%s%s' % (t, what, '-once' * once + '-first' * first)); END = ' '.join('v%d' % i for i in range(40)) + ' end-2'
FO = {'image': 'CALL view_image {"path": "/m-fo-1.png"}', 'bad': 'CALL exec_command {"cmd": 7, "x": "m-fo-1"}'}[what]
def look(when):
    end = time.time() + 6
    while True:
        items = whole(r, id); why, gone, left = compare(r, id, items=items)
        if not why or time.time() > end: break
        time.sleep(.4)
    last = r.mcp_call('get_conversation', {'sessionId': id, 'lastMessage': True})[1]
    check('%s %s %s' % (t, what, when), why + ('' if END in last else '\n      lastMessage is not whole: %r' % last[-120:]))
try:
    r.start(); id = r.launch('codex', 'Q1 a\nSAY end-1', transport=t); r.has(id, 'end-1', 40); r.settled(id)
    r.say(id, 'Q2 b\nTOOL echo m-1\nWAIT 4\n%s\nSLOW 8\nSAY %s' % (FO, END)); time.sleep(1.2)
    if not once: r.restart(); time.sleep(1)
    if not first: r.has(id, 'v8 ', 30); r.restart()
    r.has(id, 'end-2', 40); r.settled(id); look('answer over')
    r.end(id); time.sleep(1); look('stopped'); r.restart(); look('started'); r.anew(); look('imported anew'); print('%d bad' % len(bad))
finally: r.close()
