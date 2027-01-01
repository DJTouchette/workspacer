#!/usr/bin/env python3
"""One ordinary restart (SIGTERM, or kill -9) while Codex works on a turn. The first thing it does afterwards is a
call only the rollout has (a picture that is not there), then it answers. Where is the answer, and what do
`lastMessage`, `logs --last`, a hand-off and a resumed session say?   graceful.py <stream|pty> <term|kill> [n=1 calls]"""
from cody_lib import *
t, how, n = sys.argv[1], sys.argv[2], int((sys.argv[3:] or [1])[0]); r = CodyRig('graceful-%s-%s' % (t, how))
def look(when):
    time.sleep(1); c = [(k, x[-20:]) for k, x in of_chat(r, id)][3:]
    last = r.mcp_call('get_conversation', {'sessionId': id, 'lastMessage': True})[1]; cli = r.cli('logs', id, '--last'); why, _, _ = compare(r, id)
    check('%s %s: %s' % (t, how, when), ('      order: %s' % c if why else '') + ('' if 'final-answer' in last else '\n      lastMessage: ' + last[-200:]) + ('' if 'final-answer' in cli.stdout else '\n      logs --last: %r' % (cli.stdout + cli.stderr)[-200:]))
try:
    r.start(); id = r.launch('codex', 'Q1 a\nSAY end-1', transport=t); r.has(id, 'end-1', 40); r.settled(id)
    r.say(id, 'Q2 b\nTOOL echo m-1\nWAIT 5\n' + ''.join('CALL view_image {"path": "/m-fo-%d.png"}\n' % i for i in range(n)) + 'SAY the final-answer'); time.sleep(1.2)
    r.restart(hard=how == 'kill'); print('mode after the start:', r.row(id).get('mode')); ok = r.has(id, 'final-answer', 20); r.settled(id); look('turn over')
    r.restart(); look('started again'); r.end(id); look('stopped')
    r.launch('codex', 'Q3 c\nSAY end-3', resume=id, transport=t); r.has(id, 'end-3'); r.settled(id); why, _, _ = compare(r, id); check('%s %s: resumed, a turn' % (t, how), why); print('%d bad' % len(bad))
finally: r.close()
