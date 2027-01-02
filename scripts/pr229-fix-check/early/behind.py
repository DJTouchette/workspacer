#!/usr/bin/env python3
"""A message from the app that goes out behind a person's text in the line: Claude answers; then the engine is killed (or updated), at rest. In the chat once, before and after.
   behind.py draft|short|two|back [kill|update|end|agentdies] [seconds at rest]
draft: "mydraft" stands there; short: one letter; two: two messages from the app behind it; back: the prompt of an interrupted turn of the person's"""
from lib import *
what = sys.argv[1]; how = (sys.argv[2:] or ['kill'])[0]; rest = float((sys.argv[3:] or ['8'])[0]); rig = ERig('behind-%s-%s-%s' % (what, how, sys.argv[-1]), retries=3)
def look(when):
    chat = rig.chat(s.id); shown = [str(x) for k, x in chat if 'user' in k]; notes = [str(x) for k, x in chat if re.search(r'Claude (may not have got|did not get|stopped before)', str(x))]
    for w in ws: say_(sum(x.count('ask-' + w) for x in shown) == 1, '%s: %s is in the chat once' % (when, w), shown[2:])
    say_(not notes, when + ': nothing false is said', notes); db = sqlite3.connect('file:%s/data/state.db?mode=ro' % rig.root, uri=True)
    try: print('     %s: open records %s' % (when, db.execute('select step, text from unsent').fetchall()))
    except sqlite3.Error: pass
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); rig.watch(s.id); s.turn(); time.sleep(1); ws = []
    if what == 'back': [rig.raw(s.id, c.encode()) for c in 'WAIT 20']; time.sleep(.3); rig.raw(s.id, b'\r'); time.sleep(2.5); rig.esc(s.id); print('  at its prompt', rig.until_mode(8, 'input'))
    else: [rig.raw(s.id, c.encode()) for c in ('m' if what == 'short' else 'mydraft')]
    time.sleep(.6)
    for _ in range(2 if what == 'two' else 1): w, t = s.prompt(); ws.append(w); rig.say(s.id, t)
    until(lambda: any('said-' + ws[-1] in str(r['answer'].get('text')) for r in rig.requests()), 30); time.sleep(rest); look('answered')
    if how == 'end': rig.end(s.id); time.sleep(6)
    elif how == 'agentdies': os.kill(next(int(f[:-5]) for t, f, v in rig.mine()), 9); time.sleep(8)
    else: rig.down(how, 1); time.sleep(9)
    look('after ' + how); rig.restart(); time.sleep(7); look('and a restart')
finally: finish(rig, 'behind ' + ' '.join(sys.argv[1:]))
