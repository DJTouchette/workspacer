#!/usr/bin/env python3
"""Two Claude terminals in one folder on an older version, a /clear in one, a turn in the other; the version under test
takes over while they run. In the cleared one: a message, and right behind it /clear and another message (or `rest`:
/clear at rest, then a message 1 s later). Does that one reach the agent, what was the sender told, does it come with
the next one or a resume?   clear_after_update.py c27|d86 [rest]"""
from clib_here import *
old = sys.argv[1]; rest = 'rest' in sys.argv; NEWBIN = rig_module.BIN; rig = CRig('clearafter-%s-%s' % ('-'.join(sys.argv[1:]), BUILD))
def heard(w): return any('ask-' + w in str(y) for r in rig.requests() for role, y in r['turns'][-1:])
def send(s, text=None):
    w, t = s.prompt() if text is None else (None, text)
    try: a = rig.say(s.id, t)
    except Refused as e: a = 'REFUSED ' + str(e)[-110:]
    print('  sent', w or text, '->', str(a)[:160]); return w
def state(): print('     row', rig.row(aa.id).get('mode'), 'chat', aa.words()); print('     ', str(rig.chat(aa.id)[-2:])[:300])
try:
    rig_module.BIN = '/home/user/rev/bin/' + old; rig.start(); ss = [S(rig, n, 'pty') for n in ('bb', 'aa')]; bb, aa = ss
    for s in ss: w, t = s.prompt(); s.id = rig.launch('claude', t, transport='pty'); rig.has(s.id, 'said-' + w); rig.settled(s.id)
    rig.say(aa.id, '/clear'); time.sleep(3); send(bb); time.sleep(2)
    rig.kill(); rig_module.BIN = NEWBIN; rig.start(); time.sleep(3)
    w1 = send(aa); time.sleep(.0 if not rest else 3); send(aa, '/clear'); time.sleep(1 if rest else 0); w2 = send(aa)
    got = until(lambda: heard(w2), 45); say_(heard(w1), 'the first message got there'); say_(got, 'the message behind the /clear got there'); state()
    w3 = send(aa); until(lambda: heard(w3), 15); rig.settled(aa.id, 8); time.sleep(3); now = aa.words(); print('     LIVE in its own chat: after the second /clear %s' % [x for x in now if w2 in x or w3 in x]); say_(heard(w3), 'the next one'); print('     the one behind the /clear by now:', heard(w2)); state()
    rig.end(aa.id); time.sleep(1); w4, t = aa.prompt(); rig.launch('claude', t, resume=aa.id, transport='pty'); until(lambda: heard(w4), 20); time.sleep(3); say_(heard(w4), 'after a resume'); print('     the one behind the /clear by now:', heard(w2)); state()
    print('     sessions', [(r['session_id'][:8], r.get('mode'), [x for k, t in rig.chat(r['session_id']) for x in words(k, str(t))]) for r in rig.http('GET', '/sessions')[1]])
finally: done(rig)
