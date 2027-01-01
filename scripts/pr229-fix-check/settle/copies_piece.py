#!/usr/bin/env python3
"""Codex drops the answer it is writing as a message comes in between: only the chat has the piece of it. The thread goes
back later, and then a copy of its files lies in archived_sessions too. Does the piece stay?
   copies_piece.py [copies|none] [stream|pty] [stop|steer]   (`stop`: it was interrupted)"""
from settle_lib import *
import shutil
how = (sys.argv[1:] or ['copies'])[0]; t = (sys.argv[2:] or ['stream'])[0]; way = (sys.argv[3:] or ['stop'])[0]; r = CodyRig('piece-%s-%s-%s' % (how, t, way))
def mid(q): return next(i.get('uuid') or i.get('message_id') for i in r.items(id) if i['kind'] == 'user_message' and re.search(r'Q%d ' % q, i['text']))
def turn(q): r.say(id, 'Q%d x\nTOOL echo m-%d\nSAY end-%d' % (q, q, q)); r.has(id, 'end-%d' % q, 40); r.settled(id); time.sleep(.6)
def has(): return [(k, x[:22]) for k, x in shape(r, id) if k in 'UCOA']
try:
    r.start(); id = r.launch('codex', 'Q1 x\nTOOL echo m-1\nSAY end-1', transport=t); r.has(id, 'end-1', 40); r.settled(id); time.sleep(.6)
    r.say(id, 'Q2 x\nTOOL echo m-2\nSLOW 8\nSAY piece ' + ' '.join('v%d' % i for i in range(40))); r.has(id, 'v7 ', 40); way != 'stop' or r.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'}) and time.sleep(2); r.say(id, 'Q3 x\nSAY end-3'); r.has(id, 'end-3', 40); r.settled(id); time.sleep(1)
    turn(4); turn(5); r.bus('sessions.revert', {'sessionId': id, 'userMessageId': mid(5)}); time.sleep(1.2); turn(6); r.end(id); time.sleep(1); r.restart(); steady(r, id); had = has(); print('had     ', had)
    print('in the file', any(b'piece v0' in l and b'assistant' in l for f in rollouts(r) for l in open(f, 'rb')), len(rollouts(r)), 'files'); r.stop()
    if how == 'copies':
        for x in rollouts(r): to = x.replace('/sessions/', '/archived_sessions/'); os.makedirs(os.path.dirname(to), exist_ok=True); shutil.copy(x, to)
    for n in range(2): r.start(); steady(r, id); now = has(); r.stop()
    print('has then', now); check('%s %s: the piece stays' % (how, t), '' if now == had else '      lost %s, more %s' % ([x for x in had if x not in now], [x for x in now if x not in had])); r.start(); panics(r); print('%d bad' % len(bad))
finally: r.close()
