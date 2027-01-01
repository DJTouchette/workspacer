#!/usr/bin/env python3
"""Two Claude terminals of one folder, each cleared itself under an older version within a few seconds and talked on, both
open through the update. What is said in them next: in which session does it show, and for how long is it away from
its own chat?   close_open.py c27|d86 [other: `aa` only idles, was not cleared]"""
from clib_here import *
old = sys.argv[1]; other = 'other' in sys.argv; NEWBIN = rig_module.BIN; rig = CRig('closeopen-%s-%s-%s' % (old, other, BUILD))
def all_(): return {r['session_id'][:6]: [w for k, t in rig.chat(r['session_id']) for w in words(k, str(t))] for r in rig.http('GET', '/sessions')[1]}
def send(s):
    """A message by Workspacer, and whether Claude answered and the chat shows it."""
    w, t = s.prompt(); rig.say(s.id, t); got = bool(until(lambda: any(r['answer'].get('text') == 'said-' + w for r in rig.requests()), 20)); time.sleep(6); return w, got
try:
    rig_module.BIN = '/home/user/rev/bin/' + old; rig.start(); ss = []
    for n in ('aa', 'bb'):
        s = S(rig, n, 'pty').begin(); ss.append(s)
        if n == 'bb' or not other: s.clear()
        s.turn(check=False)
    N = {s.id[:6]: s.name for s in ss}; show = lambda when: print('  %-22s' % when, {N.get(i, 'x-' + i): w for i, w in all_().items()}, flush=True)
    show('older'); rig.kill(); rig_module.BIN = NEWBIN; rig.start(); time.sleep(4); show('updated')
    for s in (ss[1], ss[0], ss[1]):
        w, got = send(s); show('%s said' % w); say_(got and 'said-' + w in s.words(), '%s shows %s' % (s.name, w), 'Claude answered: %s' % got)
    time.sleep(20); show('20 s later'); rig.restart(hard=False); time.sleep(4); show('started again')
    for s in ss: s.end()
    time.sleep(1); rig.restart(hard=False); time.sleep(14); show('stopped, imported')
finally: done(rig)
