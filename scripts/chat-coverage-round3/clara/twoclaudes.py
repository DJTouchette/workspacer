#!/usr/bin/env python3
"""Workspacer Claudes in one folder, both transports, that /clear at once and
one in the other's turn, next to one started by hand that does too.  twoclaudes.py"""
from clib import *
rig = CRig('clara-two-' + BUILD)


def both(*runs):
    ts = [threading.Thread(target=r) for r in runs]; [t.start() for t in ts]; [t.join() for t in ts]


try:
    rig.start(); ss = [S(rig, n, t).begin() for n, t in (('aa', 'pty'), ('bb', 'pty'), ('cc', 'stream'), ('dd', 'stream'))]
    h = Hand(rig, '--session-id', str(uuid.uuid4())); print('by hand', h.ask(1)); rows = len(rig.http('GET', '/sessions')[1])
    # The bus is one connection: all at the same moment over the engine's own API.
    send = lambda s, text: rig.http('POST', '/sessions/%s/message' % s.id, {'text': text})
    for round in range(6):
        was = [s.file() for s in ss]
        both(*[lambda s=s: send(s, '/clear') for s in ss], lambda: h.type('/clear'))
        for s in ss: s.mem = []
        until(lambda: all(s.file() != w for s, w in zip(ss, was)), 8)
        if round % 2: time.sleep(0.5)
        say_(len({s.file() for s in ss}) == 4, 'four conversations, round %d' % round, [s.file() for s in ss])
        ps = [s.prompt() for s in ss]; both(*[lambda s=s, p=p: send(s, p[1]) for s, p in zip(ss, ps)], lambda: h.ask(round + 2))
        for s, p in zip(ss, ps): s.got(p[0])
        random.shuffle(ss)
        for s in ss[:2]: s.turn()
        if round == 2: rig.restart(); time.sleep(2)
        if round == 4: rig.restart(hard=False); time.sleep(2); [s.resume() for s in ss if rig.row(s.id).get('mode') == 'stopped']
    say_(len(rig.http('GET', '/sessions')[1]) == rows, 'no more sessions', [(r['session_id'][:8], r.get('transport'), r.get('mode')) for r in rig.http('GET', '/sessions')[1]])
    for s in ss: s.right('at the end')
    s = ss[0]; w, text = s.prompt(['TOOL cd %s && %s -p "ask-sub-01x SAY" 2>&1 | head -c 300' % (rig.project, CLI)]); rig.say(s.id, text); s.got(w); s.right('with a claude -p inside')
    p = next(x for x in ss if x.transport == 'pty' and x is not s); w, text = p.prompt(['TOOL cd %s && %s -p "ask-sub-02x SAY" 2>&1 | head -c 300' % (rig.project, CLI)]); rig.say(p.id, text); p.got(w); p.right('with a claude -p inside')
    for s in ss: s.end()
    h.quit()
    for s in ss: s.right('stopped')
    say_(len(rig.http('GET', '/sessions')[1]) == rows, 'no more sessions', '')
    rig.restart()
    for s in ss: s.right('up again'); s.resume(); s.right('resumed')
finally: done(rig)
