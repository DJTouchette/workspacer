#!/usr/bin/env python3
"""A terminal: say 1, 2; /branch; /rewind 2 in the branch and say 3; /resume back to the first conversation and say 4.
There 2 was not taken back, and the agent knows it. Does the chat have it, and where; and an import?   branch_rewind.py"""
from clib_here import *
import rewinds_lib as L
rig = CRig('branchrewind-' + BUILD); L.rig = rig; w = lambda n: ['ask-aa-0%dx' % n, 'said-aa-0%dx' % n]
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); s.turn(); first = s.file(); m = list(s.mem); rig.say(s.id, '/branch'); until(lambda: s.file() != first, 10); time.sleep(1); rig.settled(s.id); s.right('branched')
    L.rewind(s); s.turn(); now = s.words(); say_(now == w(1) + w(2) + w(3), 'in the branch: 2 is there still, as the first conversation has it', now); was = s.file(); rig.say(s.id, '/resume ' + first); until(lambda: s.file() != was, 15); time.sleep(1.5); rig.settled(s.id); s.mem = m; s.turn(); time.sleep(.5)   # its memory is checked
    now = s.words(); print('4 said    ', now); say_(now == w(1) + w(2) + w(3) + w(4), 'the chat has 2, which the agent knows, in its place', now); s.end(); time.sleep(1); rig.restart(); say_(s.words() == now, 'the same once stopped', s.words()); rig.stop(); rig.drop_chats(); rig.start(); time.sleep(.5); got = s.words(); say_(got == w(1) + w(2) + w(3) + w(4), 'an import is in order', got); say_(got == now, 'and as the saved chat was', '')
finally: done(rig)
