#!/usr/bin/env python3
"""Makes a failing walk smaller: leaves out steps as long as the same finding still shows.
   shrink.py <log of a walk2.py run> [session, as in the FAIL line]   (COV_BIN, COV_ROOTS as for the walk)"""
import os, re, subprocess, sys
log = open(sys.argv[1]).read(); steps = re.search(r'^steps: (.*)$', log, re.M)[1].split(); first = re.search(r'FAIL \[(\S+)\] step (\d+) (\S*): (\w+) \w+ (chat|the memory|the message|the conversation|subagent|the cost|refused|a fork)', log)
tag, last, who, what = first[1], first[3], (sys.argv[2:] or [first[4]])[0], first[5]; n = next((i for i, s in enumerate(steps) if s == last), len(steps) - 1); tail = ['--no-end'] if last in steps else []
steps = steps[:n + 1]; here = os.path.dirname(os.path.abspath(__file__))


def fails(ss):
    r = subprocess.run([sys.executable, here + '/walk2.py', '0', '--steps', ' '.join(ss), *tail], capture_output=True, text=True, timeout=400).stdout
    bad = bool(re.search(r'FAIL \[%s\] .*: %s \w+ %s' % (re.escape(tag), who, what), r)); print('%s  %s' % ('fails' if bad else 'holds', ' '.join(ss)), flush=True); return bad


kin = {who}                                                         # the session, and those it was forked from
for s in reversed(steps):
    a = s.split('.')
    if len(a) > 2 and a[1] == 'fork' and a[2] in kin: kin.add(a[0])
mine = [s for s in steps if s.split('.')[0] in kin or s.split('.')[0] in ('kill', 'restart', 'killdead', 'old', 'new')]
if not fails(steps): sys.exit('does not fail again: run it a few times more')
if mine != steps and fails(mine): steps = mine
i = len(steps) - 2
while i >= 0:
    less = steps[:i] + steps[i + 1:]
    if fails(less): steps = less
    i -= 1
print('\nsmallest: walk2.py 0 --steps "%s" %s' % (' '.join(steps), ' '.join(tail)))
