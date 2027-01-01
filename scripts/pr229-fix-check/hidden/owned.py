#!/usr/bin/env python3
"""Sessions of every kind that are somebody's own, made under an older build:
which have no config_root, and after the update, is each still there, whole and
resumable when the others are deleted one after the other?   owned.py"""
from hlib import *
rig = CRig('owned-%s-%s' % (OLDER, NEXT)); N = {}; S_ = {}
def add(name, s): S_[name] = s; N[s.id] = name; return s
try:
    use(OLDER); rig.start()
    a = add('A', S(rig, 'aa', 'pty').begin()); a.turn(); b = add('B', S(rig, 'bb', 'stream').begin()); b.turn()
    f = S(rig, 'ff', 'stream'); f.chat, f.mem = list(b.chat), list(b.mem); f.id = rig.bus('launch.fork', {'sessionId': b.id})['sessionId']; rig.settled(f.id); time.sleep(1); f.turn(check=False); add('FORK', f)
    g = S(rig, 'gg', 'stream'); g.chat = list(f.chat); g.id = rig.bus('launch.fork', {'sessionId': f.id})['sessionId']; rig.settled(g.id); time.sleep(1); g.mem = [None]; g.turn(check=False); add('FORKFORK', g)
    b.end(); d = add('D', S(rig, 'dd', 'pty').begin()); keys(rig, d.id, '/resume ' + b.id); time.sleep(4); typed(d)
    e = add('E', S(rig, 'ee', 'pty').begin()); keys(rig, e.id, '/branch'); time.sleep(5); typed(e); time.sleep(2)
    x = subprocess.run(['true']); name_all(rig, N); show(rig, N, 'under the older one'); print(events(rig, N))
    for s in S_.values(): rig.http('POST', '/sessions/%s/signal' % s.id, {'signal': 'SIGKILL'})
    time.sleep(32); rig.stop(); use(NEXT); rig.start(); import_all(rig); time.sleep(1); show(rig, N, 'updated'); was = {n: chat_words(rig, s.id) for n, s in S_.items()}
    for n, s in S_.items(): print(n, 'really said', s.chat, 'notices', len(notices(rig, s.id)))
    for n in list(S_):
        gone = S_.pop(n); print('delete', n, forget(rig, gone.id)[0]); rig.restart(); import_all(rig); L = lists(rig)
        for m, s in S_.items(): say_(chat_words(rig, s.id) == was[m], '%s deleted: %s whole' % (n, m), chat_words(rig, s.id)); say_(s.id in L['history'] and s.id in L['live'], '%s deleted: %s listed' % (n, m)); cp = rows(rig)[s.id]['transcript_copy']; say_(not cp or os.path.exists(json.loads(cp)['copy']), '%s deleted: the copy of %s' % (n, m))
        if S_: m, s = list(S_.items())[0]; s.chat = list(was[m]); s.mem = [None]; s.transport = rows(rig)[s.id]['transport']; s.resume(); s.end(); time.sleep(1); was[m] = list(s.chat); s.right('resumed')
    show(rig, N, 'all deleted'); panics(rig)
finally: done(rig)
