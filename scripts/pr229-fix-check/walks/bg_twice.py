#!/usr/bin/env python3
"""Background calls that end as an engine joins a Codex at rest: each result once?
   bg_twice.py <stream|pty> [megabytes of earlier conversation=0] [runs=3] [end]
end: the engine joins while the last answer is written, and the calls end around the end of that turn.
Many calls that go on after their turn, each ending 60 ms after the one before; kill -9 and start in between;
then a turn nobody disturbs, a restart, a stop, a start."""
import sys
sys.argv, args = ['walk.py'], sys.argv[1:]
from walk import *
end_ = 'end' in args; args = [a for a in args if a != 'end']
t, mb, runs = args[0], int((args[1:] or [0])[0]), int((args[2:] or [3])[0])
def double(r, id):
    c = [i['tool_use_id'] for i in whole(r, id) if i['kind'] == 'tool_result']; return sorted({x for x in c if c.count(x) > 1})
for run in range(runs):
    r = WalkRig('bgtwice-%s-%d-%d' % (t, mb, run), 'unique')
    try:
        r.start(); id = r.launch('codex', 'SAY zero', transport=t); r.has(id, 'zero'); r.settled(id); time.sleep(.5)
        for m in range(mb): r.say(id, 'SAY big-%d\n' % m + 'lorem ipsum ' * 80000); r.has(id, 'big-%d' % m, 30); r.settled(id); time.sleep(.3)
        # They wait for a file, and end one after the other from then on.
        n, go = 30, r.root + '/go'; step = .04 if end_ else .1
        call = lambda i: 'CALL exec_command ' + json.dumps({'cmd': 'while [ ! -e %s ]; do sleep .05; done; sleep %.2f; echo m-%d' % (go, i * step, i), 'yield_time_ms': 250})
        r.say(id, '\n'.join(call(i) for i in range(n)) + '\n' + ('SLOW 4\nSAY ' + 'word ' * 60 + 'first' if end_ else 'SAY first'))
        if end_:
            while not any('word' in str(x) for k, x in r.chat(id) if k == 'assistant_text'): time.sleep(.05)
            began = time.time(); r.kill(); r.start(); print('up after %.1f s' % (time.time() - began), end=' ')
            time.sleep(max(0, began + 3.6 - time.time())); open(go, 'w'); print(r.has(id, 'first', 40), end=' ')
        else: print(r.has(id, 'first', 60), end=' '); r.settled(id); time.sleep(.5); r.kill(); open(go, 'w'); r.start()
        time.sleep(n * step + 3)
        got = [double(r, id)]
        r.say(id, 'SAY second'); r.has(id, 'second', 30); r.settled(id); time.sleep(1); got.append(double(r, id))
        r.restart(); time.sleep(2); got.append(double(r, id)); r.end(id); time.sleep(1); r.restart(); got.append(double(r, id))
        check('%s %d MB run %d: every result once%s' % (t, mb, run, ', the turn ends meanwhile' if end_ else ''), '' if not any(got) else '      twice: after the join %s\n      after another turn %s\n      restart %s\n      stop and start %s' % tuple(got))
    finally: r.close()
    shutil.rmtree(r.root, ignore_errors=True)
