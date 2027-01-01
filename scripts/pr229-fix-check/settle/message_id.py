#!/usr/bin/env python3
"""The engine is killed right after a message was sent, so that only the rollout
has it. Can it still be named by a reaction (message_id), as it can where it was heard?   message_id.py <pty|stream> [s before the kill]"""
from settle_lib import *
t = sys.argv[1]; r = CodyRig('mid-' + t)
def named(): return [(i['text'][:6].replace('\n', ' ') if i['text'].startswith('Q') else 'Q1', i.get('uuid', '-')[:8], i.get('message_id', 'NONE')[:8]) for i in r.items(id) if i['kind'] == 'user_message']
try:
    r.start(); id = r.launch('codex', 'Q1 a\nTOOL echo m-1\nSAY end-1', transport=t); r.has(id, 'end-1', 40); r.settled(id); time.sleep(.6)
    # Before the chat is on disk (it is written 400 ms after the first change).
    r.say(id, 'Q2 b\nTOOL sleep 3; echo m-2\nSAY end-2')
    time.sleep(float((sys.argv[2:] or [.15])[0])); r.kill(); time.sleep(2); r.start(); time.sleep(6); r.settled(id); print('joined', named())
    check(t + ': every message of the user has a name', '' if all(x[2] != 'NONE' for x in named()) else '      %s' % named())
    print('the agent reacts to Q2:', [r.http('POST', '/sessions/%s/react' % id, {'by': 'agent', 'messageId': i.get('message_id') or i['uuid'], 'emoji': '👍'}) for i in r.items(id) if i['kind'] == 'user_message'][-1])
    r.restart(); time.sleep(2); print('again', named()); r.anew(); time.sleep(1); print('import', named())
finally: r.close()
