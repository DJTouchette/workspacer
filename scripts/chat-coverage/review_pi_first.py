#!/usr/bin/env python3
"""A Pi (in its terminal) whose request is refused: does the turn end as failed
within 40 s, when it is the session's first turn and when it is a later one?
  review_pi_first.py [sessions of each]"""
from review_lib import *
rig = ReviewRig('review-pi-first'); n = int((sys.argv + ['4'])[1])
rig.start()
try:
    ids = {(k, i): rig.launch('pi') for k in ('first', 'later') for i in range(n)}; time.sleep(3)
    for (k, i), id in ids.items():
        rig.settled(id)
        if k == 'later': rig.say(id, 'SAY good-word'); rig.has(id, 'good-word'); rig.settled(id)
    for id in ids.values(): rig.say(id, 'FAIL 401')
    time.sleep(40)
    for k in ('first', 'later'):
        got = [rig.turn_end(ids[k, i]).get('outcome') for i in range(n)]; check('a refused %s turn is reported as failed' % k, got == ['failed'] * n, (got, rig.chat(ids[k, 0])))
finally: rig.close()
