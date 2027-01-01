#!/usr/bin/env python3
"""/clear, then a fork of all, forks at a message before and after the /clear,
ask_fork, /clear inside the fork, its resume, a fork nothing was said in.
forks.py stream|pty"""
from clib import *
t = sys.argv[1]; rig = CRig('clara-forks-%s-%s' % (t, BUILD))


def fork(s, name, word=None, chat=None, mem=None):
    p = {'sessionId': s.id}
    if word:
        i = next(i for i in rig.items(s.id) if i['kind'] == 'user_message' and i['text'].startswith(word)); p['atMessageId'] = i.get('uuid') or i.get('message_id')
    f = S(rig, name, t); f.chat, f.mem = list(chat), list(mem)
    try: f.id = rig.bus('launch.fork', p)['sessionId']
    except Refused as e: say_(False, 'fork %s at %s' % (name, word), e); return None
    rig.settled(f.id); time.sleep(1.5); f.transport = rig.row(f.id).get('transport'); return f


try:
    rig.start(); s = S(rig, 'aa', t).begin(); s.turn(); s.turn(); m1 = list(s.mem); s.clear(); s.turn(); s.turn(); s.turn(); m2 = list(s.mem); all = list(s.chat)
    print(rig.row(s.id).get('transport'), s.cost(), rig.files())
    if t == 'stream':
        r = rig.http('POST', '/sessions/%s/ask-fork' % s.id, {'question': 'ask-qq-01x\nSAY said-qq-01x'}); q = [x for x in rig.requests() if x['answer'].get('text') == 'said-qq-01x']
        say_(r[0] == 200 and q and [x for z, y in q[-1]['turns'] for x in words(z, y)] == m2 + ['ask-qq-01x'], 'ask_fork knows what was said since the /clear', [r, q and q[-1]['turns'][-4:]]); s.right('after ask_fork')
    a = fork(s, 'fa', None, all, m2)
    if a: a.right('fork'); a.turn(); a.right('fork, a turn'); a.clear(); a.turn(); a.right('cleared fork'); print(rig.rowdb(a.id), a.cost()); a.end(); a.right('stopped'); rig.restart(); a.right('and up'); a.resume(); a.right('cleared fork resumed'); print('cost', a.cost())
    k = all.index('ask-aa-02x'); b = fork(s, 'fb', 'ask-aa-02x', all[:k], all[:k])
    if b: b.right('fork at one before the /clear'); b.turn(); b.end(); b.resume(); b.right('resumed')
    k = all.index('ask-aa-05x'); c = fork(s, 'fc', 'ask-aa-05x', all[:k], [x for x in all[:k] if x in m2])
    if c: c.right('fork at one after the /clear'); c.turn(); c.end(); c.resume(); c.right('resumed')
    k = all.index('ask-aa-04x'); d = fork(s, 'fd', 'ask-aa-04x', all[:k], [])
    if d: d.right('fork at the first after the /clear'); d.turn(); d.end(); d.resume(); d.right('resumed')
    e = fork(s, 'fe', None, all, m2)
    if e: e.end(); rig.restart(); time.sleep(1); e.resume(); e.right('unsaid fork of a cleared one, resumed')
    g = fork(s, 'fg', None, all, m2)
    if g: g.clear(); g.turn(); g.right('/clear first in a fork'); g.end(); g.right('stopped'); g.resume(); g.right('resumed'); print(rig.rowdb(g.id))
    h = fork(s, 'fh', None, all, m2)
    if h: h.clear(); h.end(); h.right('/clear first and last in a fork'); rig.restart(); time.sleep(1); h.resume(); h.right('resumed')
    if a:
        i = fork(a, 'fi', None, a.chat, a.mem)
        if i: i.right('fork of the cleared fork'); i.turn(); i.right('and a turn')
        k = a.chat.index('ask-aa-06x'); j = fork(a, 'fj', 'ask-aa-06x', a.chat[:k], [x for x in all[:k] if x in m2])
        if j: j.right('fork of the fork at a message of its source, after the /clear there'); j.turn(); j.right('turn')
    s.turn(); s.right('the original'); s.end(); s.right('stopped'); s.resume(); s.right('resumed'); print('cost', s.cost())
finally: done(rig)
