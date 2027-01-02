#!/usr/bin/env python3
"""A kill while the record of a message behind a person's draft is still open: at typed (step 2), at begun (3), or some ms after.   within.py [one|two] [tries=12] [claude|engine|both]"""
from lib import *
two = 'two' in sys.argv; victim = next((x for x in sys.argv[1:] if x in ('claude', 'engine', 'both')), 'engine'); tries = int(next((x for x in sys.argv[1:] if x.isdigit()), 12)); rig = ERig('within-%s-%s' % ('two' if two else 'one', victim), retries=3); hit = 0
def pid():
    for p in filter(str.isdigit, os.listdir('/proc')):
        try: a = open('/proc/%s/cmdline' % p, 'rb').read(); e = open('/proc/%s/environ' % p, 'rb').read()
        except OSError: continue
        if s.id.encode() in a and b'wks-shim' not in a and ('HOME=' + rig.home).encode() in e: return int(p)
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); rig.watch(s.id); s.turn(check=False); time.sleep(1)
    for n in range(tries):
        c0 = len(rig.chat(s.id)); ours = ['one%02d' % n] + ['two%02d' % n] * two; p = pid(); [rig.raw(s.id, c.encode()) for c in 'dr%02d' % n]; time.sleep(.4)
        db = sqlite3.connect('file:%s/data/state.db?mode=ro' % rig.root, uri=True, isolation_level=None); q = lambda: [x for x, in db.execute('select step from unsent order by nth').fetchall()]
        th = [threading.Thread(target=rig.http, args=('POST', '/sessions/%s/message' % s.id, {'text': t})) for t in ours]; [(t.start(), time.sleep(.03)) for t in th[:1]]; [t.start() for t in th[1:]]
        want, after = ((2, 0), (3, 0), (3, .05), (3, .15), (3, .3), (3, .45))[n % 6]; end = time.time() + 5
        while time.time() < end and want not in q(): pass
        time.sleep(after); at = q()
        if victim in ('claude', 'both'): os.kill(p, 9)
        if victim in ('engine', 'both'): rig.serve.kill(); rig.serve.wait(); rig.ws = None
        [t.join() for t in th]; db.close(); hit += bool(at); time.sleep(.8); victim != 'claude' and rig.start(); time.sleep(12); new = rig.chat(s.id)[c0:]; users = [str(x) for k, x in new if 'user' in k]; notes = [str(x) for k, x in new if re.search(r'Claude (may not have got|did not get|stopped before)', str(x))]
        took = ''.join(l for l in rig.last_rows(40) if '"type":"user"' in l and not '"isMeta":true' in l); ok = all(sum(u.count(t) for u in users) == 1 for t in ours) and (all(t in took for t in ours) != bool(notes))
        print('%-4s %2d: open at the kill %s (+%d ms); Claude wrote %s; the chat %s; notices %s' % ('ok' if ok else 'FAIL', n, at, after * 1000, [t for t in ours if t in took], users, notes), flush=True); ok or FAILS.append(str(n))
        if rig.row(s.id).get('mode') in ('stopped', None): w, t = s.prompt(); rig.launch('claude', t, resume=s.id, transport='pty'); rig.has(s.id, 'said-' + w, 25)
        rig.until_mode(20, 'input'); time.sleep(.8); w, t = s.prompt(); rig.say(s.id, t); rig.has(s.id, 'said-' + w, 15); rig.until_mode(20, 'input'); time.sleep(.8)     # takes along what still stands in the line
    print('   a record was open at %d of %d kills' % (hit, tries))
finally: finish(rig, 'within ' + ' '.join(sys.argv[1:]))
