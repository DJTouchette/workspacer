#!/usr/bin/env python3
"""A session of the app resumed as a terminal, and back.  switch.py"""
from clib import *
rig = CRig('clara-switch-' + BUILD)
try:
    rig.start()
    for a, b in (('stream', 'pty'), ('pty', 'stream')):
        s = S(rig, a[:2], a).begin(); s.turn(); s.clear(); s.turn(); s.end(); s.transport = b; s.resume(); print(a, '->', b, [rig.row(s.id).get(k) for k in ('transport', 'mode', 'last_event')]); s.right('as ' + b)
        s.turn(); s.clear(); s.turn(); s.right('cleared as ' + b); s.end(); s.transport = a; s.resume(); s.right('back as ' + a)
finally: done(rig)
