#!/usr/bin/env python3
"""What hangs on items of a turn that are cut and added again, as a call only the rollout has goes before them: a
reaction, a saved place (sinceSeq), a fork and an undo at the message.   react.py <stream|pty>"""
from cody_lib import *
t = sys.argv[1]; r = CodyRig('react-' + t); END = ' '.join('v%d' % i for i in range(40)) + ' end-2'
def by():
    s, c = r.http('GET', '/sessions/%s/conversation?reactions=x' % id); i = {x.get('message_id') or x.get('uuid'): (x.get('text') or '')[:12] for x in c['items']}
    return sorted((x['emoji'], i.get(x['message_id'], '??')) for x in (c.get('reactions') or {}).get('items', [])), c
def place(at=0): return json.loads(r.mcp_call('get_conversation', {'sessionId': id, 'sinceSeq': at})[1])
try:
    r.start(); id = r.launch('codex', 'Q1 a\nSAY end-1', transport=t); r.has(id, 'end-1', 40); r.settled(id)
    r.say(id, 'Q2 b\nCALL view_image {"path": "/m-fo-1.png"}\nSAY between us\nTOOL echo m-1\nSLOW 9\nSAY ' + END)
    r.has(id, 'v6 ', 30); m = lambda w: next(i.get('message_id') or i.get('uuid') for i in r.items(id) if (i.get('text') or '').startswith(w))
    for w, e in (('end-1', '👍'), ('between', '🎉'), ('v0', '❤️')): print('  react', r.http('POST', '/sessions/%s/react' % id, {'by': 'user', 'messageId': m(w), 'emoji': e}))
    time.sleep(1); before = by()[0]; at = place()['seq']; print('reactions', before, 'place', at, 'epoch', by()[1].get('epoch'))
    r.restart(); r.has(id, 'end-2', 40); r.settled(id); time.sleep(.5); after, c = by(); print('reactions', after, 'seq', c['seq'], 'epoch', c.get('epoch'))
    check(t + ' reactions', '' if after == before else '      %s' % after); why, gone, _ = compare(r, id); check(t + ' order', why); check(t + ' the call is there', '' if not gone else '      missing')
    new = place(at); kinds = [(i['kind'], str(i.get('text') or i.get('content') or i.get('input'))[:30]) for i in new['items']]
    print('     behind the place %d of before: %s' % (at, kinds)); check(t + ' the end of the answer is behind the place', '' if any('end-2' in json.dumps(i) for i in new['items']) else '      it is not')
    r.stop(); r.start(); check(t + ' reactions after a stop', '' if by()[0] == before else '      %s' % by()[0])
    r.launch('codex', 'Q3 c\nSAY end-3', resume=id, transport=t); r.has(id, 'end-3'); r.settled(id); time.sleep(.5)
    at = len(r.requests()); f = r.bus('launch.fork', {'sessionId': id, 'atMessageId': m('Q3')})['sessionId']; r.settled(f); time.sleep(1.5); print('     fork before Q3', [(k, x[-9:]) for k, x in of_chat(r, f)])
    r.bus('sessions.revert', {'sessionId': id, 'userMessageId': m('Q2')}); time.sleep(1); got = [(k, x[:12]) for k, x in of_chat(r, id)]; check(t + ' undo of the turn', '' if [k for k, _ in got] == ['U', 'A'] else '      %s' % got)
    print('     reactions', by()[0], '%d bad' % len(bad))
finally: r.close()
