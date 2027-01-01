#!/usr/bin/env python3
"""A Codex subagent that works while the engine is killed: its own chat and its parent's.   subs.py <stream|pty> [after: it is at work when the parent's turn is over] [twice]"""
from hist_lib import *
t = sys.argv[1]; r = HistRig('subs' + '-'.join(sys.argv[2:]), t); FO = 'CALL view_image {"path": "/m-fo-%d.png"}\n'
kid = lambda q: 'Q%d k\nTOOL echo m-%d1\nWAIT 4\n%sTOOL echo m-%d2\nSLOW 2\nSAY kid a b c end-%d' % (q, q, FO % (q * 10), q, q)
def kids(): return {k['id']: plain(r.bus('sessions.subagentConversation', {'sessionId': id, 'agentId': k['id']}).get('items') or []) for k in r.row(id).get('subagents') or []}
def look(when): print(when, show(plain(whole(r, id)), 40)); [print('   kid', show(k, 30)) for k in kids().values()]
try:
    r.start(); id = r.first(); r.say(id, 'Q2 b\nTOOL echo m-21\nCALL own@spawn_agent %s\n%s%sTOOL echo m-22\nSAY end-2' % (json.dumps({'message': kid(50)}), FO % 2, '' if 'after' in sys.argv else 'WAIT 7\n')); time.sleep(3); r.restart()
    if 'twice' in sys.argv: time.sleep(1.5); r.restart()
    r.has(id, 'end-2', 40); r.settled(id); time.sleep(7); look('over'); r.turn(id, 'Q3 c\nSAY end-3', 'end-3'); was = kids(); r.restart(); time.sleep(2); check('kids after a kill', differ(str(kids()), str(was)) and '      %s' % kids())
    r.end(id); time.sleep(1); a = kids() or was; judge(r, [id], ' '.join(sys.argv[1:])); b = kids(); look('import')
    for k in was: check('kid as an import', differ([x for x in was[k]], [x for x in b.get(k, []) if 'm-fo-' not in x[1] or x in was[k]])); print('       saved', show(was[k], 30))
    check('there is a kid', '' if was else '      none'); done(r)
finally: r.close()
