#!/usr/bin/env python3
"""When does the record of a message that went out behind other text go from state.db, and is the message doubled by a kill after so many seconds at rest?
   record.py taken|own <seconds at rest, or turn> [two] [update] [run]     taken: the terminal was taken over (kill -9) and a person's draft stands there; own: only the draft. two: two messages.
turn: the kill comes while Claude works at it. update: an orderly stop instead of the kill"""
from lib import *
how = sys.argv[1]; turn = sys.argv[2] == 'turn'; rest = 0 if turn else float(sys.argv[2]); rig = ERig('record-' + '-'.join(sys.argv[1:]), retries=3); log = []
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
    for _ in range(2 if 'two' in sys.argv else 1): w, t = s.prompt(['WAIT 6'] if turn else []); ws.append(w); rig.say(s.id, t); time.sleep(.05)
    if turn: until(lambda: any('ask-' + ws[0] in str(r['turns'][-1:]) for r in rig.requests()), 20, .02); time.sleep(2)
    else: until(lambda: any('said-' + ws[-1] in str(r['answer'].get('text')) for r in rig.requests()), 20); rig.until_mode(20, 'input')
    atrest = time.time(); rig.note('at rest')
    while time.time() < atrest + rest: time.sleep(.05)
    at_kill = log[-1][1] if log else None; (rig.stop if 'update' in sys.argv else rig.kill)(); killed = time.time(); rig.note('down'); time.sleep(1); rig.start(); time.sleep(9); turn and (time.sleep(9), rig.until_mode(20, 'input'), time.sleep(7), rig.restart(), time.sleep(8))
    print('  records (seconds from rest: step, text):', [(round(t - atrest, 2), list(x)) for t, x in log if t < killed + 30]); print('  open at the kill:', at_kill)
    shown = [str(x) for k, x in rig.chat(s.id) if 'user' in k]; notes = [str(x) for k, x in rig.chat(s.id) if re.search(r'Claude (may not have got|did not get|stopped before)', str(x))]
    for w in ws: say_(sum(x.count('ask-' + w) for x in shown) == 1, '%s is in the chat once' % w, shown[2:])
    say_(not notes, 'nothing false is said', notes)
finally: finish(rig, 'record ' + ' '.join(sys.argv[1:]))
