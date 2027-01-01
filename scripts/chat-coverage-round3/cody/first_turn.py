#!/usr/bin/env python3
"""The engine is killed in the very first turn of a session whose model counts its calls in a turn (call_0, call_1...):
is the call it makes after the restart there once?   first_turn.py <stream|pty> [turn|same|unique]"""
from cody_lib import *
t = sys.argv[1]; ids = (sys.argv[2:] or ['turn'])[0]; r = CodyRig('first-%s-%s' % (t, ids), ids)
def look(when):
    time.sleep(1); got = [(k, x[-8:]) for k, x in told(of_chat(r, id)) if k != 'U']; want = [(k, x[-8:]) for k, x in of_file(r, rollouts(r)[0]) if k != 'U']
    check('%s %s: %s' % (t, ids, when), '' if got == want else '      file %s\n      chat %s' % (want, got))
try:
    r.start(); id = r.launch('codex', 'Q1 a\nTOOL echo m-1\nWAIT 3\nTOOL echo m-2\nTOOL echo m-3\nSAY end-1', transport=t); time.sleep(2); r.restart(); r.has(id, 'end-1', 40); r.settled(id); look('turn over')
    r.restart(); look('started again'); r.end(id); look('stopped'); r.anew(); look('imported anew'); print('%d bad' % len(bad))
finally: r.close()
