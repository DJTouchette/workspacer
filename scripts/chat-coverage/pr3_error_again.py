#!/usr/bin/env python3
"""A failed turn's error text is in the chat once: does an engine restart, a
stop or /clear put it there a second time, at the end?
   pr3_error_again.py claude|codex [kill] [clear] [stop] [stream|pty] (the steps, in that order)"""
import sys
import pr3_more as M
from agents_lib import *
provider, steps = sys.argv[1], sys.argv[2:]
rig = M.rig


def look(id, when):
    chat = rig.chat(id); at = [n for n, (k, t) in enumerate(chat) if 'fake refusal' in str(t)]
    print('%-4s %-14s error at %s of %d; ends %s' % ('ok' if len(at) == 1 else 'FAIL', when, at, len(chat), [str(t)[:30] for _, t in chat[-3:]]), flush=True)


try:
    rig.start(); id = rig.launch(provider, 'SAY one-owl', **({'transport': 'pty'} if 'pty' in steps else {})); rig.has(id, 'one-owl'); rig.settled(id)
    rig.say(id, 'FAIL 400'); time.sleep(4); rig.settled(id)
    def turn(w): rig.say(id, 'next\nSAY ' + w); rig.has(id, w, 30); rig.settled(id)
    turn('two-owl'); look(id, 'live')
    for s in steps:
        if s == 'kill': rig.restart(); time.sleep(3)
        elif s == 'clear': rig.say(id, '/clear'); time.sleep(3); rig.settled(id)
        elif s == 'stop': rig.end(id); time.sleep(1.5); look(id, s); continue
        elif s == 'up': rig.restart(); time.sleep(1)
        else: continue
        look(id, s)
        turn('after-' + s); look(id, s + ', a turn')
finally: rig.close()
