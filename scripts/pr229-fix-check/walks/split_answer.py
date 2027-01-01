#!/usr/bin/env python3
"""A command that goes on in the background ends while the answer is written, nobody restarts anything: is the
answer one?   split_answer.py <stream|pty> [runs=2]      Also what get_conversation says the last reply is."""
import sys
sys.argv, args = ['walk.py'], sys.argv[1:]
from walk import *
from interrupted_line import line
t, runs = args[0], int((args[1:] or [2])[0]); words = ' '.join('w%d' % i for i in range(30))
for run in range(runs):
    r = WalkRig('split-%s-%d' % (t, run), 'unique'); j = None
    try:
        r.start(); j = Judge(r); id = r.launch('codex', 'SAY one', transport=t); r.has(id, 'one'); r.settled(id); time.sleep(.5)
        r.say(id, 'CALL exec_command {"cmd": "sleep 1.5; echo m-1", "yield_time_ms": 250}\nSLOW 4\nSAY ' + words); r.has(id, 'w29', 20); r.settled(id); time.sleep(1)
        chat = lambda l: ' '.join('%s:%s' % (k[:9], x[:12] + '..' + x[-8:] if k == 'assistant_text' else '') for k, _, x in flat(l)[2:])
        got = {'after the turn': chat(whole(r, id))}; last = str(r.mcp_call('get_conversation', {'sessionId': id, 'lastMessage': True})[1])
        r.restart(); time.sleep(2); got['restarted'] = chat(whole(r, id)); r.say(id, 'SAY three'); r.has(id, 'three'); r.settled(id); r.end(id); time.sleep(1); r.restart(); got['stopped, started'] = chat(whole(r, id)); got['import'] = chat(j.says(id))
        wrong = [k for k, v in got.items() if v.split(' ')[0:1] and v.count('w29') and v.count('assistant') != (1 if k in ('after the turn', 'restarted') else 2)]
        check('split %s run %d: one answer' % (t, run), '      two parts: %s' % wrong if wrong else '')
        for k, v in got.items(): print('      %-16s %s' % (k, v))
        print('      last reply:', re.sub(r'\s+', ' ', last)[:300])
    finally:
        if j: j.close()
        r.close()
    shutil.rmtree(r.root, ignore_errors=True); shutil.rmtree(j.root, ignore_errors=True)
