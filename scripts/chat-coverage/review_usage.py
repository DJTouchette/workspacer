#!/usr/bin/env python3
"""Tokens on a session's row: before a stop, after a resume without a message,
and after the next turn.   review_usage.py <provider...>"""
from review_lib import *
rig = ReviewRig('review-usage'); rig.start()
def tokens(id):
    r = rig.row(id); u = dict(r.get('usage') or {}); s = r.get('status_line') or {}
    return {k: v for d in (u, s) for k, v in d.items() if isinstance(v, (int, float)) and ('tok' in k or 'cost' in k) and v}
try:
    for p in sys.argv[1:]:
        id = rig.launch(p, 'SAY one-word'); rig.has(id, 'one-word', 100); rig.settled(id)
        for w in ('two-word', 'three-word'): rig.say(id, 'SAY ' + w); rig.has(id, w); rig.settled(id)
        time.sleep(1.5); before = tokens(id); rig.end(id); time.sleep(0.5); ended = tokens(id)
        rig.launch(p, resume=id); time.sleep(3); rig.settled(id); resumed = tokens(id)
        rig.say(id, 'SAY four-word'); rig.has(id, 'four-word'); rig.settled(id); time.sleep(1.5); after = tokens(id)
        print(p, '\n   before', before, '\n   ended', ended, '\n   resumed', resumed, '\n   next turn', after)
        big = lambda d: sum(v for k, v in d.items() if 'input' in k or 'output' in k)
        check('%s: still shown after a resume' % p, big(resumed) >= big(before) > 0, (big(before), big(resumed))); check('%s: counted on after it' % p, big(after) > big(before) > 0, (big(before), big(after)))
        rig.end(id)
finally: rig.close()
