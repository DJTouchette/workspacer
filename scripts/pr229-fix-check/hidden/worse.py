#!/usr/bin/env python3
"""Is a build worse than c27 to c27 in the flows of folder.py?
worse.py <build> [folder with the logs of pairs.sh]: each stage of each flow,
what it lost, what is another's, doubled, or in no session at all."""
# hand-91 is the conversation the user went into with /resume: no foreign words.
import ast, glob, os, re, sys
b, d = sys.argv[1], (sys.argv[2:] or ['/home/user/rev/logs/hidden'])[0]; bad = n = 0
def read(f): return {m[1].strip(): [[w for w in ast.literal_eval(x) if 'hand-91' not in w] for x in m.groups()[1:]] for m in re.finditer(r'^(.{10}) lost (\[.*?\]) \| foreign (\[.*?\]) \| twice (\[.*?\]) \| nowhere (\[.*?\]) \| foreign in the other (\[.*?\])$', open(f).read(), re.M)}
for f in sorted(glob.glob('%s/folder-*-%s.log' % (d, b))):
    g = re.sub('-%s.log$' % b, '-c27.log', f); new = read(f)
    if not os.path.exists(g): g = re.sub('-(trim|kill)-', '-', g)
    if not os.path.exists(g): print('no control', os.path.basename(f)); continue
    old = read(g); why = [] if len(new) == 6 else ['only %d stages' % len(new)]
    for s in new:
        for k, what in enumerate(('lost', 'foreign', 'twice', 'in no session', 'foreign in the other')):
            if len(new[s][k]) > len(old.get(s, [[]] * 5)[k]): why.append('%s: %s %s (c27 %s)' % (s, what, new[s][k], old.get(s, [[]] * 5)[k]))
    n += 1; bad += bool(why); print('%-4s %s %s' % ('FAIL' if why else 'ok', os.path.basename(f)[:-4], '; '.join(why)[:700]))
print('%d flows, %d worse than c27' % (n, bad))
