#!/usr/bin/env python3
"""Codex writes a call's output and its CommandExecution item at the same moment, in 1 of some 13,000 commands the
output first. What does an engine make of that?   late_item.py <stream|pty> <unique|turn>
A turn with two commands; the engine is killed in the answer; while it is away the item of the first is moved
behind its output in the rollout, as Codex writes it then; start; a turn; restart; import."""
import sys
sys.argv, args = ['walk.py'], sys.argv[1:]
from walk import *
from interrupted_line import line
t, ids = args[:2]; r = WalkRig('late-%s-%s' % (t, ids), ids); j = None
try:
    r.start(); j = Judge(r); id = r.launch('codex', 'SAY one', transport=t); r.has(id, 'one'); r.settled(id); time.sleep(.5)
    r.say(id, 'TOOL echo m-1\nTOOL echo m-2\nSLOW 4\nSAY two words and more'); r.has(id, 'two', 30); r.kill()
    f = rollouts(r)[-1]; data = open(f, 'rb').read(); L = data.splitlines(True); P = [json.loads(l)['payload'] for l in L]
    call = next(p['call_id'] for p in P if p.get('type') == 'function_call')
    a = next(i for i, p in enumerate(P) if p.get('type') == 'item_completed' and p['item'].get('id') == call); b = next(i for i, p in enumerate(P) if p.get('type') == 'function_call_output' and p['call_id'] == call)
    assert a < b; L.insert(b, L.pop(a)); new = b''.join(L); assert len(new) == len(data)
    with open(f, 'r+b') as h: h.write(new)
    r.start(); r.has(id, 'more', 20); r.settled(id); time.sleep(2); got = {'after the turn': line(whole(r, id))}
    r.say(id, 'SAY three'); r.has(id, 'three'); r.settled(id); time.sleep(.5); r.restart(); time.sleep(2); got['later'] = line(whole(r, id)); got['import'] = line(j.says(id))
    twice = [k for k, v in got.items() if v.count('C:m-1') != 1 or v.count('R:m-1') != 1]
    check('late item %s %s: the call and its result once' % (t, ids), '      not so: %s' % twice if twice else '')
    for k, v in got.items(): print('      %-16s %s' % (k, v))
finally:
    if j: j.close()
    r.close()
shutil.rmtree(r.root, ignore_errors=True); shutil.rmtree(j.root, ignore_errors=True)
