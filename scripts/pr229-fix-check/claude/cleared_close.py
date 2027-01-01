#!/usr/bin/env python3
"""Two Claude terminals in one folder on an older version, one started after the other: `aa` starts, a turn, /clear, a
turn; `bb` the same, <gap> seconds later. Then the version under test takes over while both run. Does `bb`, whose row was
right, still show what is said in it, and does a resume go on there?   cleared_close.py c27|d86 <gap>"""
from clib_here import *
old, gap = sys.argv[1], float(sys.argv[2]); NEWBIN = rig_module.BIN; rig = CRig('close-%s-%s-%s' % (old, sys.argv[2], BUILD))
try:
    rig_module.BIN = '/home/user/rev/bin/' + old; rig.start(); ss = []; at = []
    for n in ('aa', 'bb'):
        if ss: time.sleep(gap)
        s = S(rig, n, 'pty').begin(); ss.append(s); at.append(time.time()); s.clear(); s.turn(check=False); print('  on %s: %s shows' % (old, n), s.words())
    print('  %.0f s between the two /clears' % (at[1] - at[0])); was = [s.words() for s in ss]; rig.kill(); rig_module.BIN = NEWBIN; rig.start(); time.sleep(3)
    for s, w in zip(ss, was):
        rig.settled(s.id); say_(w[-1] in s.words(), '%s: what was said last is there' % s.name, s.words()); n = len(FAILS); s.mem = [None]; s.turn(); ok = len(FAILS) == n; print('     %s: a new message and its answer %s' % (s.name, 'show' if ok else 'do NOT show'))
    print(len(rig.http('GET', '/sessions')[1]), 'sessions, started 2')
    for s in ss:
        s.end(); w, t = s.prompt(); rig.launch('claude', t, resume=s.id, transport='pty'); rig.has(s.id, 'said-' + w, 30); r = [r for r in rig.requests() if r['answer'].get('text') == 'said-' + w]; knew = [x for role, y in r[-1]['turns'] for x in words(role, y)] if r else None; say_(bool(knew) and 'said-%s-03x' % s.name in knew, '%s: resumed where something was said last' % s.name, knew)
finally: done(rig)
