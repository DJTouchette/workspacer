#!/usr/bin/env python3
"""The random transcripts of ida_trees.py in a real Claude terminal: resumed on
the first part, the rest written to its file piece by piece while the engine
tails it (kill -9 in between for some), then stopped.  Compared with the model.
   ida_trees_live.py <count> <seed> one|answered"""
from ida_lib import *
count, seed, how = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
src = open('/home/user/rev/ida/ida_trees.py').read(); ns = dict(globals(), count=count, seed=seed, how=how, R=random.Random(seed)); exec(src[src.index('def grow'):src.index('def main')], ns); grow, R = ns['grow'], ns['R']


def main():
    rig = IdaRig('ida-live-%s-%d' % (how, seed)); rig.seed(); cases = []
    for n in range(count):
        t = Tree('%d-%d' % (seed, n)); tips = [None]; grow(t, tips, 3); tips = tips * (1 if how == 'one' else 2); grow(t, tips, R.randint(4, 12)); id = str(uuid.uuid4())
        cut = R.randint(3, len(t.rows)); open(rig.file_of(id), 'w').write(t.lines(0, cut)); rig.add(id, path=rig.file_of(id), age=n, transport='pty'); cases.append((t, cut, id))
    try:
        rig.start()
        for n, (t, cut, id) in enumerate(cases):
            rig.launch('claude', None, resume=id, transport='pty'); rig.settled(id, 20); at = cut
            while at < len(t.rows):
                to = min(len(t.rows), at + R.randint(1, 9)); open(rig.file_of(id), 'a').write(t.lines(at, to)); at = to; time.sleep(R.choice([0.1, 0.5, 0.9]))
                if R.random() < 0.1: rig.restart()
            time.sleep(1.2); rig.settled(id)
            rows = [json.loads(l) for l in open(rig.file_of(id))]; rows = [r for r in rows if r.get('uuid') and not r.get('isMeta')]
            want = expected(rows)
            def got(): return [i.get('text') or i.get('content') or i.get('id') for i in rig.items(id)]
            live = got(); rig.end(id); time.sleep(0.3); off = got(); db = [x for _, x in rig.saved(id)]
            ok = live == want if how == 'one' else sorted(live) == sorted(want)
            check(ok, 'case %d live (%d rows, %d at the start)' % (n, len(rows), cut), 'missing %s too many %s' % ([x for x in want if x not in live], [x for x in live if x not in want] or [x for x in live if live.count(x) > 1] or 'order'))
            check(off == live == db, 'case %d the same once stopped' % n, (len(off), len(live), len(db)))
    finally: rig.close(); report('live trees %s %d' % (how, seed))


main()
