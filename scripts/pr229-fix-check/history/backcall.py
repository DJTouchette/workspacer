#!/usr/bin/env python3
"""No engine is killed: a turn with a call only the rollout has, another turn, and the user goes back to before that one.
   backcall.py <stream|pty> [restart: then the engine is killed at rest] [fork: a fork at the message instead] [far: one more turn between] [twice: back twice] [preback: back once before all that] [prekill: one kill at rest before all that] [keys: in the terminal, Esc Esc Enter]"""
from hist_lib import *
t = sys.argv[1]; r = HistRig('backcall' + ''.join(sys.argv[2:]), t); FO = 'CALL view_image {"path": "/m-fo-%d.png"}\n'
try:
    r.start(); id = r.first()
    if 'prekill' in sys.argv: r.restart(); time.sleep(2); r.settled(id)
    if 'preback' in sys.argv: r.turn(id, 'Q8 h\nSAY end-8', 'end-8'); r.bus('sessions.revert', {'sessionId': id, 'userMessageId': r.mid(id, 'Q8')}); time.sleep(1.5)
    r.turn(id, 'Q2 b\nTOOL echo m-2\n' + FO % 2 + 'SAY end-2', 'end-2'); r.turn(id, 'Q3 c\nSAY end-3', 'end-3')
    if 'far' in sys.argv: r.turn(id, 'Q5 e\n' + FO % 5 + FO % 6 + 'TOOL echo m-7\nSAY end-5', 'end-5'); r.turn(id, 'Q6 f\nSAY end-6', 'end-6')
    last = 'Q6' if 'far' in sys.argv else 'Q3'; print(show(plain(whole(r, id))))
    if 'fork' in sys.argv: id = r.bus('launch.fork', {'sessionId': id, 'atMessageId': r.mid(id, last)})['sessionId']; time.sleep(2)
    elif 'keys' in sys.argv: [(r.http('POST', '/sessions/%s/input' % id, {'text': k, 'newline': False}), time.sleep(.8)) for k in ('\x1b', '\x1b', '\r')]; time.sleep(1.5); r.http('POST', '/sessions/%s/input' % id, {'text': '\x15', 'newline': False})
    else: print('back', r.bus('sessions.revert', {'sessionId': id, 'userMessageId': r.mid(id, last)})['ok']); time.sleep(1.5)
    if 'twice' in sys.argv: r.turn(id, 'Q7 g\nSAY end-7', 'end-7'); r.bus('sessions.revert', {'sessionId': id, 'userMessageId': r.mid(id, 'Q7')}); time.sleep(1.5)
    print(show(plain(whole(r, id))))
    if 'restart' in sys.argv: r.restart(); time.sleep(2); r.settled(id); print(show(plain(whole(r, id))))
    print('lastMessage:', r.mcp_call('get_conversation', {'sessionId': id, 'lastMessage': True})[1][-200:])
    r.turn(id, 'Q4 d\nSAY end-4', 'end-4'); judge(r, [id], ' '.join(sys.argv[1:])); print('import', show(plain(whole(r, id)))); done(r)
finally: r.close()
