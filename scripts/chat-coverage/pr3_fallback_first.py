#!/usr/bin/env python3
"""Codex's app-server does not start, so the session falls back to a terminal:
is the message it was launched with sent, and how long does that take? The codex
here is a wrapper that refuses `app-server`.   pr3_fallback_first.py [runs]"""
import os, sys
import rig as R
from agents_lib import *
wrap = R.ROOTS + '/fallback-cli'; os.makedirs(wrap, exist_ok=True)
for f in os.listdir(R.CLIS):
    if f != 'codex' and not os.path.lexists(wrap + '/' + f): os.symlink(os.path.realpath(R.CLIS + '/' + f), wrap + '/' + f)
open(wrap + '/codex', 'w').write('#!/bin/sh\nfor a in "$@"; do [ "$a" = app-server ] && exit 1; done\nexec node %s "$@"\n' % os.path.realpath(R.CLIS + '/codex')); os.chmod(wrap + '/codex', 0o755)
R.CLIS = wrap; rig = AgentsRig('pr3-fallback-first')
try:
    rig.start()
    for run in range(int((sys.argv[1:] or ['3'])[0])):
        began = time.time(); id = rig.launch('codex', 'SAY first-%d-rook' % run)
        ok = rig.has(id, 'first-%d-rook' % run, 40); print('%-4s the first message is answered, %.0f s %s' % ('ok' if ok else 'FAIL', time.time() - began, [(k, str(t)[:60]) for k, t in rig.chat(id)]), flush=True)
        rig.say(id, 'SAY second-%d-rook' % run); rig.has(id, 'second-%d-rook' % run, 30); print('     then', [(k, str(t)[:60]) for k, t in rig.chat(id)][1:], flush=True); rig.end(id)
finally: rig.close()
