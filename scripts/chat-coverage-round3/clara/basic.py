#!/usr/bin/env python3
"""Several /clears in a row, with and without words between, then stop, resume,
resume, /clear after it, restart.   basic.py stream|pty"""
from clib import *
t = sys.argv[1]; rig = CRig('clara-basic-%s-%s' % (t, BUILD))
try:
    rig.start(); s = S(rig, 'aa', t).begin(); s.turn(); print(rig.cli and s.cost())
    s.clear(); s.turn(); s.fail(); s.clear(); s.clear(); s.turn(); s.right('running'); print(rig.rowdb(s.id), rig.files(), s.cost())
    s.end(); s.right('stopped'); s.resume(); s.right('resumed'); s.end(); s.resume(); s.right('resumed again')
    s.clear(); s.turn(); s.right('cleared after the resume'); rig.restart(); s.right('killed'); s.turn(); rig.restart(hard=False); s.right('restarted'); s.turn() if s.rig.row(s.id).get('mode') != 'stopped' else s.resume()
    s.clear(); s.end(); s.right('a /clear last'); print(rig.rowdb(s.id), rig.files()); s.resume(); s.right('resumed after a last /clear')
    s.clear(); s.turn(); s.end(); s.right('end'); print(rig.rowdb(s.id), rig.files(), s.cost())
    rig.stop(); rig.drop_chats(); rig.start(); s.right('imported')
    f = S(rig, 'bb', t, **s.more); f.id = rig.launch('claude', None, transport=t); rig.settled(f.id); time.sleep(1); f.clear(); f.turn(); f.right('/clear as the first thing'); f.clear(); f.turn(); f.end(); f.resume(); f.right('and resumed')
finally: done(rig)
