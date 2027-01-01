#!/usr/bin/env python3
"""Held messages in the terminal app: shown with the reason, sent with Q once
and in order, also in a second app; Q in the composer is a letter.
  review_held.py <provider> [stop|fail]"""
from apps_lib import Tui, trim, row
import apps_lib
from review_lib import *

p, how = sys.argv[1], sys.argv[2]; rig = ReviewRig('review-held-%s-%s' % (p, how))
def asked(w): return sum(w in str(t) for k, t in rig.chat(id) if k == 'user_message')
def flat(t): return re.sub(r' +', ' ', t.screen())
import re
rig.start()
try:
    id = apps_lib.named(rig, p, 'SAY ready-word'); rig.has(id, 'ready-word', 100); rig.settled(id)
    a = Tui(rig, 180, 45, 'a').start(); b = Tui(rig, 180, 45, 'b').start()
    rig.say(id, 'SLOW 8\nSAY long-word and more words to say' if how == 'stop' else 'LATE 4\nSAY x\nFAIL 400'); until(lambda: rig.row(id).get('mode') == 'responding', 10)
    for w in ('held-one', 'held-two'): print('queued', str(rig.bus('sessions.queueAdd', {'sessionId': id, 'text': 'SAY ' + w}))[:120])
    if how == 'stop': time.sleep(1); rig.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'})
    snap = lambda: next(s for s in rig.bus('sessions.snapshots', {}) if s['sessionId'] == id)
    until(lambda: snap().get('queuePaused'), 25); print('hub', {k: snap().get(k) for k in ('mode', 'queuePaused', 'queueHeld', 'lastTurn')}, 'queued', len(snap().get('queuedMessages') or []))
    for t in (a, b): t.open(row(p))
    line = [l for l in flat(a).splitlines() if 'held' in l and '[Q]' in l]; check('the held messages are shown with the reason', bool(line), line or trim(a.screen())[-900:]); a.save('review-held-' + how)
    a.keys('i'); a.type('Quick'); print('composer:', [l.strip()[:100] for l in flat(a).splitlines() if 'Quick' in l]); check('Q in the composer is a letter', 'Quick' in a.screen() and not asked('held-one')); a.keys('C-u', 'Escape')
    for t in (a, b): t.keys('Q', pause=0)      # both at once
    ok, took = until(lambda: rig.has(id, 'held-two', 1), 30); rig.settled(id); time.sleep(2)
    check('Q sends them all, once each, in order', ok and asked('held-one') == 1 and asked('held-two') == 1, (took, [(k, str(t)[-30:]) for k, t in rig.chat(id)]))
    gone = [l for l in flat(a).splitlines() if '[Q]' in l]; check('the notice is gone', not gone, gone)
    a.close(); b.close()
finally: rig.close()
print('%d failed' % len(FAILS))
