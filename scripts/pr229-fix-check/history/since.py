#!/usr/bin/env python3
"""A reader with a saved place (sinceSeq), and then the whole chat is settled and written again: does he get all that is new,
and a reaction too?   since.py <stream|pty> <back|hack>"""
from hist_lib import *
t, way = sys.argv[1:3]; r = HistRig('since-' + way, t); FO = 'CALL view_image {"path": "/m-fo-%d.png"}\n'
def place(at=0): return json.loads(r.mcp_call('get_conversation', {'sessionId': id, 'sinceSeq': at})[1])
def brief(c): return [str(i.get('text') or i.get('content') or i.get('input'))[:14] for i in c['items']]
try:
    r.start(); id = r.first(); r.turn(id, 'Q2 b\n%sTOOL echo m-2\nSAY end-2' % (FO % 2), 'end-2'); r.turn(id, 'Q3 c\nSAY end-3', 'end-3'); at = place()['seq']; print('place', at)
    if way == 'back': r.turn(id, 'Q4 d\nSAY end-4', 'end-4'); r.bus('sessions.revert', {'sessionId': id, 'userMessageId': r.mid(id, 'Q4')}); time.sleep(1.5)
    else: r.end(id); r.stop(); forget_place(r); r.start(); time.sleep(1); r.resume(id)
    c = place(at); print('at once', c['seq'], brief(c)); r.say(id, 'Q5 e\nTOOL echo m-5\nWAIT 3\n%sSAY end-5' % (FO % 5)); time.sleep(1.2); r.restart(); r.has(id, 'end-5', 30); r.settled(id); time.sleep(.5)
    c = place(at); print('later', c['seq'], brief(c)); check('%s %s: all that is new is behind the place' % (t, way), '' if all(w in json.dumps(c) for w in ('Q5 e', 'm-5', 'm-fo-5', 'end-5')) and c['seq'] >= at else '      %s' % brief(c)); done(r)
finally: r.close()
