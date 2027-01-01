#!/usr/bin/env python3
"""N1, N3: a Claude terminal that rests, while its row says 'responding' for good and
what is sent to it waits.   stuck.py tool|text|down
tool, text: interrupted (sessions.signal SIGINT) in a tool call, in an answer; down: the
engine is killed right behind a message and is back after the turn ended."""
from clib_here import *
how = sys.argv[1]; rig = CRig('stuck-%s-%s' % (how, BUILD))
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); rig.settled(s.id); time.sleep(1); w, t = s.prompt({'tool': ['TOOL sleep 20'], 'text': ['SLOW 20'], 'down': []}[how]); t += ' ' + ' '.join('zz%02d' % i for i in range(40)) * (how == 'text'); rig.say(s.id, t)
    if how == 'down': time.sleep(.1); rig.kill(); time.sleep(2); rig.start()
    else: time.sleep(4); rig.bus('sessions.signal', {'sessionId': s.id, 'signal': 'SIGINT'})
    at = time.time(); ok = until(lambda: rig.row(s.id).get('mode') == 'input', 45); say_(ok is True, 'at its prompt again after %.0f s' % (time.time() - at), [rig.row(s.id).get('mode'), 'interrupt_unanswered', rig.row(s.id).get('interrupt_unanswered')])
    v, u = s.prompt(); print('sent:', rig.say(s.id, u)); say_(bool(until(lambda: any(r['answer'].get('text') == 'said-' + v for r in rig.requests()), 20)), 'the next message reaches the agent', rig.row(s.id).get('mode'))
finally: done(rig)
