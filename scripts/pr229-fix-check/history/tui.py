#!/usr/bin/env python3
"""Typed into the Codex terminal itself: /new, /compact, going back (Esc Esc Enter).   tui.py <new|undo|undo-kill|compact>"""
from hist_lib import *
case = sys.argv[1]; r = HistRig('tui-' + case, 'pty'); FO = 'CALL view_image {"path": "/m-fo-%d.png"}\n'
def keys(*k):
    for x in k: print('key', repr(x), r.http('POST', '/sessions/%s/input' % id, {'text': x, 'newline': False})[0]); time.sleep(.8)
def joined(q, kills=1): r.say(id, 'Q%d b\nTOOL echo m-%d1\nWAIT 3\n%sTOOL echo m-%d2\nSLOW 2\nSAY a b c end-%d' % (q, q, FO % (q * 10), q, q)); time.sleep(1.3); r.restart(); r.has(id, 'end-%d' % q, 40) or check('turn ends', '      no end-%d' % q); r.settled(id); time.sleep(.6); print(show(plain(whole(r, id)), 30), flush=True)
def screen(): s = r.http('GET', '/sessions/%s/output' % id, raw=True)[1]; return re.sub(r'\x1b\[[0-9;?]*[a-zA-Z]', '', str(s))[-600:]
try:
    r.start(); id = r.first(); joined(2); print('thread', r.thread(id).get('thread'))
    if case == 'new': keys('/new', '\r'); time.sleep(3); print('thread', r.thread(id).get('thread')); joined(3); joined(4); print('thread', r.thread(id).get('thread'))
    if case == 'undo': r.turn(id, 'Q3 c\nSAY end-3', 'end-3'); joined(4); keys('\x1b', '\x1b', '\r'); time.sleep(2); print(show(plain(whole(r, id)), 30)); keys(*['\x7f'] * 0, '\x15'); joined(5)
    if case == 'compact': keys('/compact', '\r'); time.sleep(3); joined(3)
    if case == 'undo-kill': joined(4); keys('\x1b', '\x1b', '\r'); r.restart(); time.sleep(2); print(show(plain(whole(r, id)), 30)); keys('\x15'); joined(5)
    print(len(rollouts(r)), 'rollouts'); judge(r, [id], case); print('import', show(plain(whole(r, id)), 30)); done(r)
finally: r.close()
