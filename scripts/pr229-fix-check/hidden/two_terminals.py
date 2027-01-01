#!/usr/bin/env python3
"""Two Claude terminals in one folder under an older build: a /clear in the
first. Whose words are in the second's chat after the update?
H_OLDER=c27|d86 H_NEXT=p4|p3 two_terminals.py"""
from hlib import *
rig = CRig('two-terminals-%s-%s' % (OLDER, NEXT)); N = {}
try:
    use(OLDER); rig.start(); a = S(rig, 'aa', 'pty').begin(); N[a.id] = 'A'; b = S(rig, 'bb', 'pty').begin(); N[b.id] = 'B'; b.turn()
    keys(rig, a.id, '/clear'); time.sleep(4); typed(a); time.sleep(2); typed(b); time.sleep(3)
    name_all(rig, N); show(rig, N, 'under the older one'); print(events(rig, N))
    for x in (a, b): rig.http('POST', '/sessions/%s/signal' % x.id, {'signal': 'SIGKILL'})
    time.sleep(33); rig.stop(); use(NEXT); rig.start(); import_all(rig); time.sleep(1); show(rig, N, 'updated'); rules(rig, [a, b], N, 'updated'); b.mem = [None]; b.resume(); rules(rig, [a, b], N, 'B resumed'); b.end(); panics(rig)
finally: done(rig)
