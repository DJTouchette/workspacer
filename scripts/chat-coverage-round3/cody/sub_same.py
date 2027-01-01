#!/usr/bin/env python3
"""Codex subagents whose calls have the same ids as the parent's (call_0 everywhere): each chat has its own calls and
results, live, killed while the child works, stopped, imported anew.   sub_same.py [same|turn|unique] [kill]"""
from cody_lib import *
ids = (sys.argv[1:] or ['same'])[0]; r = CodyRig('subsame-' + ids, ids)
def look(when):
    time.sleep(1.5); c = of_chat(r, id); mine = [x for k, x in c if k in 'CO' and x.startswith('m-p')]; subs = r.row(id).get('subagents') or []; out = []
    for s in subs:
        st, k = r.http('GET', '/sessions/%s/subagents/%s/conversation' % (id, s['id'])); out.append([x for k_, x in of_chat(r, id, k.get('items', []) if st == 200 else []) if k_ in 'CO' and x.startswith('m-')] if st == 200 else st)
    want = ['m-p1', 'm-p1', 'm-p2', 'm-p2']; kid = ['m-c1', 'm-c1', 'm-c2', 'm-c2']
    check('%s %s: the parent\'s' % (ids, when), '' if mine == want else '      %s' % [(k, x[:40]) for k, x in c[1:]]); check('%s %s: the child\'s' % (ids, when), '' if out == [kid] else '      %s' % out)
try:
    r.start(); child = 'TOOL echo m-c1\nWAIT 3\nTOOL echo m-c2\nSAY child-done'
    id = r.launch('codex', 'Q1 a\nTOOL echo m-p1\nCALL own@spawn_agent %s\nWAIT 5\nTOOL echo m-p2\nSAY end-1' % json.dumps({'message': child}))
    if 'kill' in sys.argv: time.sleep(2.5); r.restart()
    r.has(id, 'end-1', 40); r.settled(id); look('live'); r.restart(); look('killed, up'); r.end(id); look('stopped'); r.anew(); look('imported anew'); print('%d bad' % len(bad))
finally: r.close()
