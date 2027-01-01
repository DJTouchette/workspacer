#!/usr/bin/env python3
"""`/branch` typed in a Claude terminal: it goes on in a copy of its
conversation under a new id. Chat, memory, cost; a failed turn in it; then
stop, resume, kill.   branch.py"""
from clib import *
rig = CRig('clara-branch-' + BUILD)
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); s.turn(); s.fail(); s.turn(); print(s.cost(), rig.files()); was = s.file()
    rig.say(s.id, '/branch'); until(lambda: s.file() != was, 8); time.sleep(1.5); rig.settled(s.id); print('row', rig.rowdb(s.id)); print(rig.files()); print(s.cost())
    s.right('branched'); s.turn(); s.right('a turn'); print('cost', s.cost(), 'answers', len([1 for w in s.chat if w.startswith('said')])); rig.restart(); time.sleep(1); s.right('killed'); s.end(); s.right('stopped'); s.resume(); s.right('resumed'); s.clear(); s.turn(); s.end(); s.resume(); s.right('cleared, resumed'); print('cost', s.cost(), rig.files())
    print([(k, str(t)[:50]) for k, t in rig.chat(s.id)])
    rig.say(s.id, '/rewind') if False else None
    r = S(rig, 'bb', 'pty').begin(); import rewinds_lib as L; L.rig = rig; L.rewind(r); r.turn(); r.right('the first message taken back'); r.clear(); r.turn(); L.rewind(r); r.turn(); r.right('the first after a /clear taken back'); r.end(); rig.restart(); r.right('stopped, up'); r.resume(); r.right('resumed')
finally: done(rig)
