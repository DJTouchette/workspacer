#!/usr/bin/env python3
"""Codex in a terminal whose first turn is over before the engine joined: does
the row go to "input", and is the turn's end known?   pr3_terminal_row.py [n] [seconds the turn takes]"""
import sys
from agents_lib import *
rig = AgentsRig('pr3-terminal-row'); bad = 0; n = int((sys.argv[1:] or ['5'])[0])
try:
    rig.start()
    for i in range(n):
        began = time.time(); id = rig.launch('codex', 'hi\nSLOW %s\nSAY one-finch' % (sys.argv[2] if len(sys.argv) > 2 else '0'), transport='pty'); said = rig.has(id, 'one-finch', 20); at = time.time() - began
        ok = rig.settled(id, 15); row = rig.row(id); bad += not ok
        print('%-4s %d: answer in the chat %s after %.1f s; 15 s on the row says %s, last_turn %s' % ('ok' if ok else 'FAIL', i, said, at, row.get('mode'), row.get('last_turn')), flush=True)
        rig.end(id)
    print('stuck %d of %d' % (bad, n))
finally: rig.close()
