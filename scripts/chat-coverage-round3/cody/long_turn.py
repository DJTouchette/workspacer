#!/usr/bin/env python3
"""A turn of many calls: one only the rollout has (a picture that is not there), then N that both have, then an
answer in whose middle the engine is killed.   long_turn.py <stream|pty> [N=110] [early|late|none]"""
from cody_lib import *
t, N, where = sys.argv[1], int((sys.argv[2:] or [110])[0]), (sys.argv[3:] or ['early'])[0]
r = CodyRig('long-%s-%d-%s' % (t, N, where)); END = ' '.join('v%d' % i for i in range(40)) + ' end-2'
def look(when):
    end = time.time() + 6
    while True:
        items = r.http('GET', '/sessions/%s/conversation?limit=2000' % id)[1]['items']
        why, gone, left = compare(r, id, items=items)
        if not why or time.time() > end: break
        time.sleep(.4)
    said = [i['text'] for i in items if i['kind'] == 'assistant_text']
    last = r.mcp_call('get_conversation', {'sessionId': id, 'lastMessage': True})[1]
    check('%s N=%d %s: %s' % (t, N, where, when), why + ('' if END in said else '\n      the answer is in parts: %s' % [x[:30] + '…' + x[-20:] for x in said[1:]]) + ('' if END in last else '\n      lastMessage is not whole: %r' % last[-160:]))
    print('     %d items, not shown %s' % (len(items), gone))
try:
    r.start(); id = r.launch('codex', 'Q1 a\nSAY end-1', transport=t); r.has(id, 'end-1', 40); r.settled(id)
    fo = 'CALL view_image {"path": "/m-fo-1.png"}\n'; many = ''.join('TOOL echo m-%d\n' % i for i in range(N))
    r.say(id, 'Q2 b\n' + {'early': fo + many, 'late': many + fo, 'none': many}[where] + 'SLOW 8\nSAY ' + END)
    r.has(id, 'v8 ', 90); r.restart(); r.has(id, 'end-2', 40); r.settled(id); look('answer over')
    r.end(id); time.sleep(1); look('stopped'); r.anew(); look('imported anew'); print('%d bad' % len(bad))
finally: r.close()
