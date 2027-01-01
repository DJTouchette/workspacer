"""A Claude terminal that runs on while the engine changes, with /clear typed on one of them: does what is said next stand in its own chat, and is there a second session in History?
   ghost.py V1,V2[,V3] [times]   each version: one message, /clear, one message (the last: only messages); `v-` = without /clear there     source kit/env.sh first"""
import sys
from lib import *
vs = sys.argv[1].split(','); times = int(sys.argv[2]) if len(sys.argv) > 2 else 2
for k in range(times):
    home = '%s/ghost' % ROOT; shutil.rmtree(home, ignore_errors=True); os.makedirs(home); id = str(uuid.uuid4()); said_on = []
    for n, v in enumerate(vs):
        e = Engine(v.rstrip('-'), home); last = n == len(vs) - 1
        def turn(first=False):
            c = code(); said_on.append((v, c)); t = 'please zu%s now' % c
            st, rep = e.launch('claude-pty', id, t) if first else e.say(id, t)
            if st != 200: print('   !', v, st, rep)
            time.sleep(4)
        e.until(lambda: n == 0 or e.mode(id), 10); time.sleep(1); turn(n == 0)
        if not last and not v.endswith('-'): e.say(id, '/clear'); time.sleep(1.5); turn()
        if last:
            turn(); time.sleep(8); mine = said(e.items(id)); others = [s for s in e.get('/sessions')[1] if (s.get('session_id') or s.get('id')) != id]; hist = [r for r in (lambda h: h.get('sessions') or h.get('rows') or h.get('entries') or [])(e.get('/history?limit=50')[1]) if (r.get('session_id') or r.get('id')) != id]
            print('%s run %d: its own chat has %s' % ('->'.join(vs), k, ', '.join('%s (%s)' % ('yes' if 'u:' + c in mine and 'b:' + c in mine else 'NO', 'said on ' + w) for w, c in said_on)))
            print('      other sessions listed: %d, in History: %d; found twice: %s' % (len(others), len(hist), [c for _, c in said_on if v in (NEW, 'head') and len({h['session_id'] for h in e.search('zu' + c)['results']}) > 1]))
            for o in others: print('      ', (o.get('session_id') or o.get('id'))[:8], o.get('mode'), said(e.items(o.get('session_id') or o.get('id'))))
        e.kill()
    kill_all(home)
