#!/usr/bin/env python3
"""A command that is interrupted: how often is the call in the chat, before and after a restart at rest, and in an import?
   interrupted.py <stream|pty> <unique|turn|same> [seconds the command takes=20] [runs=1]
Two turns with a command, the second interrupted; kill -9 and start; a third turn; restart; import."""
import sys
sys.argv, args = ['walk.py'], sys.argv[1:]
from walk import *
t, ids, secs, runs = args[0], args[1], (args[2:] or ['20'])[0], int((args[3:] or [1])[0])
from interrupted_line import line
for run in range(runs):
    r = WalkRig('interrupted-%s-%s-%d' % (t, ids, run), ids); j = None
    try:
        r.start(); j = Judge(r); id = r.launch('codex', 'TOOL echo m-1\nSAY one', transport=t); r.has(id, 'one'); r.settled(id); time.sleep(.5)
        r.say(id, 'TOOL sleep %s; echo m-2\nSAY two' % secs)
        while 'm-2' not in str([i for i in r.items(id) if i['kind'] == 'tool_use']): time.sleep(.05)
        time.sleep(.3); r.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'}); time.sleep(2); r.settled(id); got = {'live': line(whole(r, id))}
        r.restart(); time.sleep(2); got['restart at rest'] = line(whole(r, id))
        r.say(id, 'SAY three'); r.has(id, 'three'); r.settled(id); time.sleep(.5); got['a turn later'] = line(whole(r, id))
        r.restart(); time.sleep(2); got['and a restart'] = line(whole(r, id)); got['import'] = line(j.says(id))
        twice = [k for k, v in got.items() if v.count('C:m-2') != 1]
        check('%s %s %s s, run %d: the call is there once' % (t, ids, secs, run), '      not in: %s' % twice if twice else '')
        bare = [k for k, v in got.items() if k != 'live' and 'R:' not in v.split('C:m-2')[-1].split(' U')[0]]
        check('%s %s %s s, run %d: the call has a result after a restart' % (t, ids, secs, run), '      not in: %s' % bare if bare else '')
        for k, v in got.items(): print('      %-16s %s' % (k, v))
    finally:
        if j: j.close()
        r.close()
    shutil.rmtree(r.root, ignore_errors=True); shutil.rmtree(j.root, ignore_errors=True)
