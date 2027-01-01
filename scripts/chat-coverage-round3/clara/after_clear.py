#!/usr/bin/env python3
"""A message sent right behind a /clear, at rest and in a running turn: does
the agent get it, and does the chat have it?   after_clear.py stream|pty"""
from clib import *
t = sys.argv[1]; rig = CRig('clara-behind-%s-%s' % (t, BUILD))
try:
    rig.start(); s = S(rig, 'aa', t).begin(); res = {}
    for how in (sys.argv[2:] or ['rest', 'busy']) * 4:
        until(lambda: rig.row(s.id).get('mode') == 'input', 8); time.sleep(1); print('     mode', rig.row(s.id).get('mode')); busy = how == 'busy'
        if busy: w, p = s.prompt(['SLOW 2']); rig.say(s.id, p); time.sleep(.5)
        rig.say(s.id, '/clear'); gap = random.choice([0, .05, .3]); time.sleep(gap); v, p = s.prompt(); r = None
        try: r = rig.say(s.id, p)
        except Refused as e: res.setdefault(how, []).append((gap, 'REFUSED', str(e)[-90:])); continue
        got = bool(until(lambda: any(q['answer'].get('text') == 'said-' + v for q in rig.requests()), 12)); shown = bool(until(lambda: 'said-' + v in s.words(), 4)) 
        res.setdefault(how, []).append((gap, 'agent got it' if got else 'agent never got it', 'in chat' if shown else 'NOT in chat', 'ask in chat' if 'ask-' + v in s.words() else '', r))
    for k, v in res.items(): print(k); [print('   ', x) for x in v]
finally: rig.close()
