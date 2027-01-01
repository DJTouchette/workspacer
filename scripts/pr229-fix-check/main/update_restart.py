#!/usr/bin/env python3
"""Orderly restarts as an update does them (WORKSPACER_AGENT_SHIM=detach: agents go on), with N Codex sessions at
work at once. Every one goes on, answers, and its chat is its rollout.   update_restart.py <stream|pty|mixed> [N=5] [rounds=3]"""
import sys; sys.path.insert(0, '/home/user/rev/cody')
from cody_lib import *
t, N, rounds = sys.argv[1], int((sys.argv[2:] or [5])[0]), int((sys.argv[3:] or [3])[0])
class Up(CodyRig):
    def env(self): return dict(super().env(), WORKSPACER_AGENT_SHIM='detach')
r = Up('update-%s-%d' % (t, N))
how = lambda i: t if t != 'mixed' else ('stream', 'pty')[i % 2]
try:
    r.start(); ids = [r.launch('codex', 'Q1 a\nSAY end-1-%d' % i, transport=how(i)) for i in range(N)]
    for i, id in enumerate(ids): r.has(id, 'end-1-%d' % i, 90); r.settled(id)
    for q in range(2, rounds + 2):
        for i, id in enumerate(ids):
            r.say(id, 'Q%d b\nTOOL echo m-%d-%d-a\nWAIT %s\nCALL view_image {"path": "/m-fo-%d-%d.png"}\nTOOL echo m-%d-%d-b\nSLOW 4\nSAY %s end-%d-%d' % (q, q, i, (3, 0, 6)[(q + i) % 3], q, i, q, i, ' '.join('v%d' % k for k in range(30)), q, i))
        time.sleep((1.2, 3, .5)[q % 3]); r.stop(); time.sleep((0, 2, 5)[q % 3]); r.start()
        modes = [r.row(id).get('mode') for id in ids]; print('round', q, 'modes at the start', modes)
        for i, id in enumerate(ids):
            ok = r.has(id, 'end-%d-%d' % (q, i), 60); r.settled(id, 20); check('%s %d of %d round %d: went on and answered' % (how(i), i, N, q), '' if ok else '      mode %s, %s' % (r.row(id).get('mode'), of_chat(r, id)[-3:]))
        time.sleep(.6)
        for i, id in enumerate(ids): why, gone, left = compare(r, id, rollouts(r, json.load(open(r.home + '/.workspacer/codex-threads/%s.json' % id))['thread_id'])[-1]); check('%s %d round %d: chat is the rollout' % (how(i), i, q), why + (' missing %s' % gone if gone else ''))
        for i, id in enumerate(ids):
            if r.row(id).get('mode') in ('stopped', None): r.launch('codex', 'Q%d00 again\nSAY back-%d' % (q, i), resume=id, transport=how(i)); r.has(id, 'back-%d' % i); r.settled(id)
    print('%d bad' % len(bad))
finally: r.close()
