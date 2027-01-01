#!/usr/bin/env python3
"""Two Claude terminals in one folder under an older build: a /clear in the
first. Whose words are in the second's chat after the update?
H_OLDER=c27|d86 H_NEXT=p4|p3 two_terminals.py [one|clearback]"""
from hlib import *
rig = CRig('two-terminals-%s-%s' % (OLDER, NEXT)); N = {}
try:
    use(OLDER); rig.start(); a = S(rig, 'aa', 'pty').begin(); N[a.id] = 'A'; b = S(rig, 'bb', 'pty').begin(); N[b.id] = 'B'; b.turn()
    keys(rig, a.id, '/clear'); time.sleep(4); typed(a); time.sleep(2); typed(b); time.sleep(3)
    name_all(rig, N); show(rig, N, 'under the older one'); print(events(rig, N))
    a.end(); b.end(); time.sleep(1); rig.stop(); use(NEXT); rig.start(); import_all(rig); show(rig, N, 'updated')
    got = chat_words(rig, b.id); say_(got == b.chat, 'B has its own words and no others', got)
    print('notice A', notices(rig, a.id), 'B', notices(rig, b.id)); b.mem = [None]; b.resume(); print('B resumed', b.words(), rig.requests()[-1]['turns']); panics(rig)
finally: done(rig)
