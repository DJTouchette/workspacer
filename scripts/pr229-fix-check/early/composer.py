#!/usr/bin/env python3
"""What is in Claude's composer after an interrupt: compact (Esc in /compact), first (Esc before the first word)? Enter alone is typed then."""
from lib import *
import html
rig = ERig('composer-' + sys.argv[1])
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); rig.watch(s.id); s.turn(); time.sleep(1)
    if sys.argv[1] == 'compact': rig.compacts(wait=20); rig.say(s.id, '/compact'); time.sleep(3)
    else: w, t = s.prompt(['WAIT 20']); rig.say(s.id, t); time.sleep(3)
    rig.esc(s.id); time.sleep(3); n = len(rig.requests()); raw = rig.screen(6000); print('SCREEN', repr(raw[-2500:]))
    rig.compacts(); rig.raw(s.id, b'zz-typed'); time.sleep(.5); rig.raw(s.id, b'\r'); time.sleep(5); print('requests after Enter', [(r['answer'], r['turns'][-1][1][-200:]) for r in rig.requests()[n:]]); rig.story()
    for r in rig.last_rows(4): print('ROW', r[:500])
finally: rig.close()
