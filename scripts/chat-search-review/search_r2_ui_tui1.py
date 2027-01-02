"""M1 and M2 in wks-tui, many times."""
from search_r2_ui_lib import *
tag = sys.argv[1] if len(sys.argv) > 1 else 'a'
rig, ids, tx = base('r2ui-tui1' + tag); t = None; random.seed(tag)
try:
    bad = n = 0
    for run in range(3):
        t = T(rig, 150, 40, name='t%d' % run); t.start()
        for k in range(7):
            b = random.choice([2000, 3300, 1200, 90, 333, 800, 45, 2950, 399, 401, 640, 1601]) + random.randrange(5); q = 'number%dx' % b
            if tx[len(tx) - b][1].find(q) < 0: continue
            stay = k % 3 == 2
            if stay: t.keys(LEAD, '/', pause=.2); t.type(q, 1)
            else: t.look(q)
            s0 = t.go(.3); time.sleep(3); s1 = t.screen(); time.sleep(2); s2 = t.screen(); r = [ok_at(x, tx, b) for x in (s0, s1, s2)]; n += 1; bad += not (r[1] and r[2])
            print(run, 'stay' if stay else 'esc', q, r, '' if r[2] else body(s2)[:3], flush=True)
        t.close()
    print('M1: wrong', bad, 'of', n)
    t = T(rig, 150, 40, name='m2'); t.start()
    for rep in range(3):
        for q in ('otter', 'beaver', 'lynx paw'):
            w = backs(rig, ids['long'], tx, q)
            for nth, b in enumerate(w):
                t.look(q, nth=nth); s = t.go(3.5); ok = ok_at(s, tx, b); print('M2', rep, q, nth, 'back', b, 'OK' if ok else 'WRONG top %s %s' % (top_of(s, tx), body(s)[:6]), flush=True)
    t.look('puffin'); print('hits puffin', backs(rig, ids['long'], tx, 'puffin'), [l[34:130].strip() for l in t.list.splitlines()[4:7]]); s = t.go(4); print(body(s)[:4]); t.save('tui1-puffin')
finally:
    if t: t.close()
    rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
