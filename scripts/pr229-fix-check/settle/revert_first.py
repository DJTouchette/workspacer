#!/usr/bin/env python3
"""The user takes back the FIRST message of a Codex chat and says something else; the engine is killed while Codex
works on that, and Codex goes on with a call it tells no driver of.   revert_first.py <stream|pty> [first|second] [turn|unique|same]
`second`: the same with the second message taken back, where the new file names an earlier turn."""
from settle_lib import *
t, back = sys.argv[1], (sys.argv[2:] or ['first'])[0]; ids = (sys.argv[3:] or ['unique'])[0]; r = CodyRig('rf-%s-%s-%s' % (t, back, ids), ids)
try:
    r.start(); id = r.launch('codex', 'Q1 a\nTOOL echo m-1\nSAY end-1', transport=t); r.has(id, 'end-1', 40); r.settled(id); time.sleep(.5)
    r.say(id, 'Q2 b\nTOOL echo m-2\nSAY end-2'); r.has(id, 'end-2', 40); r.settled(id); time.sleep(.5)
    q = 'Q1' if back == 'first' else 'Q2'
    mid = next(i.get('uuid') or i.get('message_id') for i in r.items(id) if i['kind'] == 'user_message' and q + ' ' in i['text'])
    r.bus('sessions.revert', {'sessionId': id, 'userMessageId': mid}); time.sleep(1); print('after going back', shape(r, id))
    r.say(id, 'Q3 c\nTOOL echo m-3a\nCALL view_image {"path": "/m-fo-3.png"}\nTOOL echo m-3b\nSLOW 8\nSAY ' + ' '.join('v%d' % i for i in range(40)) + ' end-3')
    r.has(id, 'v8 ', 40); r.restart(); r.has(id, 'end-3', 40); r.settled(id); had = steady(r, id)
    print("chat", had)
    r.end(id); time.sleep(1); had = steady(r, id)
    judge(r, id, had, '%s back to the %s, ids %s: chat = import' % (t, back, ids)); panics(r); print('%d bad' % len(bad))
finally: r.close()
