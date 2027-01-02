#!/usr/bin/env python3
"""A terminal that this engine took over from one before it (kill -9, or an update): interrupted there before Claude's first word, then a message from the app. It arrives once,
is in the chat once, and nothing false is said; that it may stand behind the old prompt is known. Then one more, which goes alone.
   takenover.py kill|update [working|rest|draft|ctrls|compact] [run]
working: taken over while that turn runs; rest: at rest, and the turn is sent after; draft: a person's draft stands there; ctrls: put aside with Ctrl+S; compact: /compact canceled"""
from lib import *
how, when = sys.argv[1], (sys.argv[2:] or ['working'])[0]; rig = ERig('takenover-%s-%s-%s' % (how, when, sys.argv[-1]), retries=3)
def rows(): return [(r['message']['content'] if isinstance(r['message']['content'], str) else '\n'.join(p.get('text') or '' for p in r['message']['content'])) for r in map(json.loads, rig.last_rows(10 ** 6)) if r.get('type') == 'user' and not r.get('isMeta')]
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); rig.watch(s.id); s.turn(); time.sleep(1); w0, t = s.prompt(['WAIT 25'])
    if when in ('draft', 'ctrls'): [rig.raw(s.id, c.encode()) for c in 'mydraft']; time.sleep(.3)
    if when == 'ctrls': rig.raw(s.id, b'\x13'); time.sleep(.4)
    if when == 'working': rig.say(s.id, t); time.sleep(1.5)
    if when == 'compact': rig.compacts(wait=25); rig.say(s.id, '/compact'); time.sleep(1.5)
    rig.down(how, 1.5); time.sleep(1.5)
    if when not in ('working', 'compact'): rig.say(s.id, t); time.sleep(2.5)
    rig.esc(s.id); say_(rig.until_mode(10, 'input'), 'at its prompt', rig.row(s.id).get('mode')); rig.compacts(); w, u = s.prompt(); rig.say(s.id, u); until(lambda: any('ask-' + w in x for x in rows()), 20); time.sleep(3)
    got = [x for x in rows() if 'ask-' + w in x]; shown = [str(x) for k, x in rig.chat(s.id) if 'user' in k and 'ask-' + w in str(x) or k == 'slash_command' and 'ask-' + w in str(x)]; notes = [str(x) for k, x in rig.chat(s.id) if re.search(r'Claude (may not have got|did not get|stopped before)', str(x))]
    print('  sent: %r' % [x[:260] for x in got]); say_(sum(x.count('ask-' + w) for x in got) == 1, 'the message arrived once', got); say_(len(shown) == 1 or when == 'compact', 'it is in the chat once', shown); say_(not notes, 'nothing false is said', notes)
    if when in ('draft', 'ctrls'): out = rig.screen(200000); say_(any('mydraft' in x for x in rows()) or 'mydraft' in out[-6000:], 'the draft is still somewhere', rows()[-2:]); print('  draft sent along:', [x[:80] for x in rows() if 'mydraft' in x])
    rig.until_mode(40, 'input'); rig.restart(); time.sleep(6); shown = [x for k, x in rig.chat(s.id) if 'user' in k and 'ask-' + w in str(x)]; say_(len(shown) == 1 or when == 'compact', 'after a kill and a start it is there once', shown); rig.until_mode(20, 'input'); when == 'ctrls' or rig.arrives(s)
finally: finish(rig, 'takenover %s %s' % (how, when))
