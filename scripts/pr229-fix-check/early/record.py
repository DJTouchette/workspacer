#!/usr/bin/env python3
"""When does the record of a message that went out behind other text go from state.db, and is the message doubled by a kill after so many seconds at rest?
   record.py taken|own <seconds at rest> [two] [run]     taken: the terminal was taken over (kill -9) and a person's draft stands there; own: only the draft. two: two messages"""
from lib import *
how = sys.argv[1]; rest = float(sys.argv[2]); rig = ERig('record-' + '-'.join(sys.argv[1:]), retries=3); log = []
def poll():
    last = None; db = None
    while not rig.over:
        try:
            db = db or sqlite3.connect('file:%s/data/state.db?mode=ro' % rig.root, uri=True, isolation_level=None)
            now = tuple(db.execute('select step, substr(text, 1, 10) from unsent where session_id=? order by nth', (s.id,)).fetchall())
            if now != last: log.append((time.time(), now)); last = now
        except sqlite3.Error: pass
        time.sleep(.01)
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); rig.watch(s.id); s.turn(); time.sleep(1); threading.Thread(target=poll, daemon=True).start()
    if how == 'taken': rig.down('kill', 1); time.sleep(1.5)
    [rig.raw(s.id, c.encode()) for c in 'mydraft']; time.sleep(.6); ws = []
    for _ in range(2 if 'two' in sys.argv else 1): w, t = s.prompt(); ws.append(w); rig.say(s.id, t); time.sleep(.05)
    until(lambda: any('said-' + ws[-1] in str(r['answer'].get('text')) for r in rig.requests()), 20); rig.until_mode(20, 'input'); atrest = time.time(); rig.note('at rest')
    while time.time() < atrest + rest: time.sleep(.05)
    at_kill = log[-1][1] if log else None; rig.kill(); killed = time.time(); rig.note('kill'); time.sleep(1); rig.start(); time.sleep(9)
    print('  records (seconds from rest: step, text):', [(round(t - atrest, 2), list(x)) for t, x in log if t < killed + 30]); print('  open at the kill:', at_kill)
    shown = [str(x) for k, x in rig.chat(s.id) if 'user' in k]; notes = [str(x) for k, x in rig.chat(s.id) if re.search(r'Claude (may not have got|did not get|stopped before)', str(x))]
    for w in ws: say_(sum(x.count('ask-' + w) for x in shown) == 1, '%s is in the chat once' % w, shown[2:])
    say_(not notes, 'nothing false is said', notes)
finally: finish(rig, 'record ' + ' '.join(sys.argv[1:]))
