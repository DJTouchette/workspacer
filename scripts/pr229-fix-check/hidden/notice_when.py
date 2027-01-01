#!/usr/bin/env python3
"""A Claude session cleared under an older build that lost sight of a part: does
its chat say so, once, and what comes of the notice?
notice_when.py <how> <clears> [commands]
how: soon     a terminal; the newer build starts within seconds of its end
     late     half a minute after it
     alive    the terminal stays open through the update, ended under the newer one
     app      the same in the app, half a minute after its end
     appalive the same in the app, its agent running through the update
commands: some slash commands before the /clear, which the chat counts too
A second session in the same folder misses nothing and is to say nothing."""
from hlib import *
mode, clears, more = sys.argv[1], int(sys.argv[2]), 'commands' in sys.argv; rig = CRig('notice-%s-%s-%s' % ('-'.join(sys.argv[1:]), OLDER, NEXT)); N = {}; app = mode.startswith('app'); alive = mode.endswith('alive')
try:
    use(OLDER); rig.start(); o = S(rig, 'oo', 'stream').begin(); N[o.id] = 'OTHER'; t = S(rig, 'aa', 'stream' if app else 'pty').begin(); N[t.id] = 'T'; o.turn()
    if more:
        for c in ('/cost', '/context', '/cost'): rig.say(t.id, c); time.sleep(2); rig.settled(t.id)
    for _ in range(clears):
        if app: rig.say(t.id, '/clear'); time.sleep(3); rig.settled(t.id); w, x = t.prompt(); rig.say(t.id, x); t.chat += ['ask-' + w, 'said-' + w]; say_(rig.has(t.id, 'said-' + w, 20), 'answered ' + w); rig.settled(t.id)
        else: keys(rig, t.id, '/clear'); time.sleep(4); typed(t)
    time.sleep(2); ended = time.time(); name_all(rig, N); show(rig, N, 'under the older one'); kill = lambda s: rig.http('POST', '/sessions/%s/signal' % s.id, {'signal': 'SIGKILL'})
    if alive: rig.kill()
    else: kill(t); kill(o); time.sleep(2 if mode == 'soon' else 33); rig.stop()
    use(NEXT); rig.start(); seen = []
    def look(what):
        n = len(notices(rig, t.id)); lost = [w for w in t.chat if w not in chat_words(rig, t.id)]; seen.append((n, bool(lost))); print('%3d s after, %s: %d notices, lost %s, the other %d' % (time.time() - ended, what, n, lost, len(notices(rig, o.id))), flush=True)
    time.sleep(1); look('first start'); import_all(rig); time.sleep(1); look('after an import')
    if alive:
        t.mem = [None]; rig.settled(t.id); w, x = t.prompt(); t.chat += ['ask-' + w, 'said-' + w]; r = rig.http('POST', '/sessions/%s/message' % t.id, {'text': x}); print('a message', r, rig.has(t.id, 'said-' + w, 10)); look('a turn on'); kill(t); kill(o); time.sleep(33); look('ended')
    for wait in (20 if mode == 'soon' else 3, 1): rig.restart(hard=False); time.sleep(wait); look('another start'); import_all(rig); time.sleep(1); look('after an import')
    show(rig, N, 'in the end'); n, lost = seen[-1]; say_(n == (1 if lost else 0), 'in the end it says so once if something is missing', seen); say_(not notices(rig, o.id), 'the other one says nothing'); last(rig, t, 'stopped')
    t.mem = [None]; t.transport = rows(rig)[t.id]['transport']; t.resume(); look('resumed'); last(rig, t, 'resumed'); t.end(); time.sleep(1); import_all(rig); look('ended again'); rig.restart(); import_all(rig); look('started again'); say_(seen[-1][0] <= n or n == 0 and seen[-1][0] <= 1, 'not said twice', seen)
    print('order', [(k, str(x)[:28]) for k, x in rig.chat(t.id)]); rules(rig, [t, o], N, 'at last'); print('delete', forget(rig, t.id)[0]); rig.restart(); import_all(rig); time.sleep(1); say_(not rig.chat(t.id) and t.id not in rows(rig), 'deleted: nothing comes back', rig.chat(t.id)); panics(rig)
finally: done(rig)
