#!/usr/bin/env python3
"""A model that calls everything call_0: turns 1 and 2, an engine restart at rest (so the chat's place in the
rollout is after them), then turn 3, whose calls begin while the engine is away or right as it is killed.
Is every call of turn 3 in the chat?   same_gap.py <stream|pty> [same|turn|unique] [norest: without that restart]"""
from cody_lib import *
t = sys.argv[1]; ids = (sys.argv[2:] or ['same'])[0]; r = CodyRig('samegap-%s-%s' % (t, ids) + '-norest' * ('norest' in sys.argv), ids)
def look(when):
    end = time.time() + 6
    while True:
        why, gone, left = compare(r, id)
        if not (why or left) or time.time() > end: break
        time.sleep(.4)
    check('%s %s %s' % (t, ids, when), why + ('\n      without a result: %s' % left if left else ''))
try:
    r.start(); id = r.launch('codex', 'Q1 a\nTOOL echo m-1a\nTOOL echo m-1b\nSAY end-1', transport=t); r.has(id, 'end-1', 40); r.settled(id)
    r.say(id, 'Q2 b\nTOOL echo m-2a\nTOOL echo m-2b\nSAY end-2'); r.has(id, 'end-2'); r.settled(id); look('two turns live')
    if 'norest' not in sys.argv: r.restart(); r.settled(id); look('restart at rest')
    r.say(id, 'Q3 c\nWAIT 1.5\nTOOL echo m-3a\nTOOL echo m-3b\nWAIT 2\nTOOL echo m-3c\nSAY end-3'); time.sleep(.9); r.kill(); time.sleep(1.6); r.start()
    r.has(id, 'end-3'); r.settled(id); look('two calls made while the engine was away')
    r.restart(); r.settled(id); look('another restart')
    r.end(id); time.sleep(1); look('stopped'); r.restart(); look('started')
    r.launch('codex', 'Q4 d\nTOOL echo m-4a\nSAY end-4', resume=id, transport=t); r.has(id, 'end-4'); r.settled(id); look('resumed, a turn')
    r.anew(); look('imported anew'); print('%d bad' % len(bad))
finally: r.close()
