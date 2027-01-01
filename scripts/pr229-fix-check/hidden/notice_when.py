#!/usr/bin/env python3
"""A Claude terminal cleared twice under an older build (the second part became a
session of its own): when does its chat say that a part may be missing?
notice_when.py soon|late|alive|app
soon: the newer one starts within seconds of its end, and again and again;
late: half a minute after it; alive: the terminal stays open through the update
and is ended under the newer one; app: the same /clear in the app, `soon`."""
from hlib import *
mode = sys.argv[1]; rig = CRig('notice-%s-%s-%s' % (mode, OLDER, NEXT)); N = {}
try:
    use(OLDER); rig.start(); t = S(rig, 'aa', 'stream' if mode == 'app' else 'pty').begin(); N[t.id] = 'T'
    for _ in range(2):
        if mode == 'app': rig.say(t.id, '/clear'); time.sleep(3); rig.settled(t.id); w, x = t.prompt(); rig.say(t.id, x); print(rig.has(t.id, 'said-' + w, 20)); rig.settled(t.id)
        else: keys(rig, t.id, '/clear'); time.sleep(4); typed(t)
    time.sleep(2); ended = time.time()
    if mode != 'alive': rig.http('POST', '/sessions/%s/signal' % t.id, {'signal': 'SIGKILL'}); time.sleep(2); rig.stop()
    else: rig.kill()
    name_all(rig, N)
    if mode == 'late': time.sleep(30)
    use(NEXT); rig.start(); seen = []
    def look(what): n = len(notices(rig, t.id)); seen.append(n); print('%3d s after its end, %s: %d notices' % (time.time() - ended, what, n), flush=True)
    time.sleep(1); look('first start'); import_all(rig); time.sleep(1); look('after an import')
    if mode == 'alive': show(rig, N, 'updated, open'); keys(rig, t.id, 'ask-aa-09x'); time.sleep(3); t.end() if rig.row(t.id).get('mode') != 'stopped' else rig.http('POST', '/sessions/%s/signal' % t.id, {'signal': 'SIGKILL'}); time.sleep(2); look('ended')
    for wait in (3, 20, 1): rig.restart(hard=False); time.sleep(wait); look('another start'); import_all(rig); time.sleep(1); look('after an import')
    show(rig, N, 'at the end'); say_(seen[-1] == 1, 'it says so in the end', seen); panics(rig)
finally: done(rig)
