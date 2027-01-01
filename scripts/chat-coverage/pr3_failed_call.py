#!/usr/bin/env python3
"""Codex calls that never ran (a picture that is not there, bad arguments) are
only in its file: where do they stand in the chat once an engine reads that?
   pr3_failed_call.py [pty|stream] [cut] [compact]   (what came between)"""
import sys
from agents_lib import *
transport = (sys.argv[1:] or ['pty'])[0]
rig = AgentsRig('pr3-failed-call-' + transport)


def order(id, when):
    kinds = [(i['kind'], str(i.get('text') or i.get('name') or i.get('content'))[:50].replace('\n', ' | ')) for i in rig.items(id)]
    call = next((n for n, (k, t) in enumerate(kinds) if t == 'view_image'), None); said = next((n for n, (k, t) in enumerate(kinds) if t == 'one-heron'), None)
    print('%-4s %-22s call at %s, its turn\'s answer at %s, of %d' % ('ok' if call is None or call < said else 'FAIL', when, call, said, len(kinds)), flush=True)
    for k in kinds: print('       ', *k)


try:
    rig.start()
    id = rig.launch('codex', 'CALL view_image {"path": "/nope.png"}\nSAY one-heron', transport=transport); rig.has(id, 'one-heron'); rig.settled(id)
    for w in ('two-heron', 'three-heron'): rig.say(id, 'SAY ' + w); rig.has(id, w); rig.settled(id)
    if 'cut' in sys.argv:
        rig.say(id, 'SLOW 9\nSAY ' + 'cut ' * 20); time.sleep(3); rig.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'}); time.sleep(1); rig.settled(id)
        rig.say(id, 'SAY after-cut'); rig.has(id, 'after-cut'); rig.settled(id)
    if 'compact' in sys.argv: rig.http('POST', '/sessions/%s/compact' % id, {}); time.sleep(3); rig.settled(id)
    time.sleep(1); order(id, 'running')
    rig.restart(); time.sleep(3); order(id, 'after kill -9')
    rig.say(id, 'SAY four-heron'); rig.has(id, 'four-heron'); rig.settled(id); rig.end(id); time.sleep(1); order(id, 'stopped')
finally: rig.close()
