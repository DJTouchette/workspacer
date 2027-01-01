#!/usr/bin/env python3
"""A terminal says 1, 2, 3; a fork of it in which nothing is said, ended. In the terminal all is taken back (/rewind to
the first message) and another said. Then the fork is resumed with a message. Does that reach Claude, or is it told why
not?   fork_gone.py [norewind]"""
from clib_here import *
import rewinds_lib as L
rig = CRig('forkgone-' + BUILD); L.rig = rig
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); s.turn(); s.turn(); f = S(rig, 'ff', 'stream'); f.id = rig.bus('launch.fork', {'sessionId': s.id})['sessionId']; rig.settled(f.id); time.sleep(1); rig.end(f.id); time.sleep(.5)
    if 'norewind' not in sys.argv: L.rewind(s, 3); s.turn()
    print('fork before', f.words())
    try: print('launch says', rig.launch('claude', 'ask-ff-01x\nSAY said-ff-01x', resume=f.id, transport='stream'))
    except Refused as e: print('refused:', str(e)[-300:])
    ok = rig.has(f.id, 'said-ff-01x', 15); print('mode', rig.row(f.id).get('mode'), 'the last items', [(k, str(t)[:160]) for k, t in rig.chat(f.id)][-4:]); say_(ok, 'the message in the fork is answered', '')
finally: done(rig)
