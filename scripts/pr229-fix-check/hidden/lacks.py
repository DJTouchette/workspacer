#!/usr/bin/env python3
"""What the chats lack in the runs of scope.txt, beside what they lack on main: same_second.py only prints it.
lacks.py <log dir of the build> <log dir of main>     More than on main is a finding (a word and its answer count 2)."""
import glob, os, re, sys


def lacks(path):
    found = re.finditer(r'^     (\S+(?:, \S+)?) (\w+) lacks \[([^\]]*)\]', open(path).read(), re.M)
    return {(m[1], m[2]): len(m[3].split(',')) for m in found}


def case(path): return re.sub(r'^.*?h-', '', os.path.basename(path))


main = {}
for path in glob.glob(sys.argv[2] + '/*h-*.log'):
    for k, n in lacks(path).items(): main.setdefault(case(path), {}).setdefault(k, n)
    main.setdefault(case(path), {})
more = 0
for path in sorted(glob.glob(sys.argv[1] + '/*h-*.log')):
    if case(path) not in main: continue
    bad = {k: (n, main[case(path)].get(k, 0)) for k, n in lacks(path).items() if n > main[case(path)].get(k, 0)}
    if bad: more += 1; print('MORE', os.path.basename(path), bad)
print('%d runs lack more than main' % more)
