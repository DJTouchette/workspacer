#!/usr/bin/env python3
"""Random transcripts with rewinds against a brute-force model (expected() in
ida_lib.py): read whole, and grown in pieces with the chat read in between,
some over an engine restart.   ida_trees.py <count> <seed> one|two|plain|answered
one: one writer that goes back; two: two writers on one conversation; plain: two
that never go back; answered: nor write twice without an answer."""
from ida_lib import *
count, seed, how = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
R = random.Random(seed)


def grow(t, tips, steps):
    """One turn or a rewind for one of the writers."""
    for _ in range(steps):
        w = R.randrange(len(tips)); tip = tips[w]; byid = {r['uuid']: r for r in t.rows}
        if tip and how not in ('plain', 'answered') and R.random() < 0.3:
            # Back to before one of the messages of its own branch.
            mine, at = [], tip
            while at: mine += [at] if said(byid[at]) else []; at = byid[at]['parentUuid']
            tip = byid[R.choice(mine)]['parentUuid'] if mine else tip
            if tip is None and len(t.rows) > 1 and R.random() < 0.7: tip = tips[w]
        tip = t.user(tip)
        if how != 'answered' and R.random() < 0.15: tip = t.user(tip)          # two in a row
        if how == 'answered' or R.random() < 0.75:
            for _ in range(R.randrange(3)):
                if R.random() < 0.3:                      # two calls side by side
                    a = t.call(tip); ca = t.rows[-1]; b = t.call(a); cb = t.rows[-1]
                    t.result(a, ca['message']['content'][0]['id']); tip = t.result(b, cb['message']['content'][0]['id'])
                else: a = t.call(tip); tip = t.result(a, t.rows[-1]['message']['content'][0]['id'])
            tip = t.reply(tip)
            if R.random() < 0.5: tip = t.between(tip)
        tips[w] = tip


def main():
    rig = IdaRig('ida-trees-%s-%d' % (how, seed)); rig.seed(); cases = []
    for n in range(count):
        t = Tree('%d-%d' % (seed, n)); tips = [None]; grow(t, tips, R.randint(1, 3)); tips = tips * (2 if how != 'one' else 1); grow(t, tips, R.randint(1, 12))
        cuts = sorted(R.sample(range(1, len(t.rows) + 1), min(len(t.rows), R.randint(0, 5)))) + [len(t.rows)]
        ids = [str(uuid.uuid4()), str(uuid.uuid4())]; cases.append((t, cuts, ids))
        for id in ids: open(rig.file_of(id), 'w').close(); rig.add(id, path=rig.file_of(id), age=n)
    wrong = {'whole': [], 'pieces lost': [], 'pieces extra': [], 'pieces doubled': [], 'pieces order': []}
    try:
        rig.start()
        for step in range(7):
            for n, (t, cuts, ids) in enumerate(cases):
                if step == 0: open(rig.file_of(ids[0]), 'w').write(t.lines()); got = [x for k, x in rig.chat(ids[0])] if 0 else None
                if step < len(cuts):
                    open(rig.file_of(ids[1]), 'a').write(t.lines(cuts[step - 1] if step else 0, cuts[step])); rig.items(ids[1])
            if step in (2, 4): rig.restart(hard=step == 2)
        for n, (t, cuts, ids) in enumerate(cases):
            want = expected(t.rows); rig.items(ids[0]); rig.items(ids[1]); time.sleep(0.01)
        time.sleep(1)
        for n, (t, cuts, ids) in enumerate(cases):
            want = expected(t.rows)
            def got(id):
                out = []
                for i in rig.items(id): out.append(i.get('text') or i.get('content') or i.get('id'))
                return out
            whole, pieces = got(ids[0]), got(ids[1])
            if whole != want: wrong['whole'].append((n, [x for x in want if x not in whole], [x for x in whole if x not in want]))
            if [x for x in want if x not in pieces]: wrong['pieces lost'].append((n, cuts, [x for x in want if x not in pieces]))
            if [x for x in pieces if x not in want]: wrong['pieces extra'].append((n, cuts, [x for x in pieces if x not in want]))
            if len(set(pieces)) != len(pieces): wrong['pieces doubled'].append((n, cuts))
            if sorted(pieces) == sorted(want) and pieces != want: wrong['pieces order'].append((n, cuts, want, pieces))
            if [i[1] for i in rig.saved(ids[1])] != [x for x in pieces]: check(False, 'case %d: chats.db is not what is served' % n, (rig.saved(ids[1]), pieces))
        for what, w in wrong.items(): check(not w, '%s: %d of %d' % (what, len(w), count), w[:2])
        json.dump([[n, t.rows, cuts] for n, (t, cuts, _) in enumerate(cases)], open(rig.root + '/cases.json', 'w')); json.dump(wrong, open(rig.root + '/wrong.json', 'w'))
    finally: rig.close(); report('trees %s seed %d' % (how, seed))


main()
