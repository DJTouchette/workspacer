#!/usr/bin/env python3
"""`send --wait` on a busy machine: is the reply printed the whole one, of this
turn?   review_send.py <provider> [rounds] [agents at once]"""
import concurrent.futures as cf
from review_lib import *

provider, rounds, wide = sys.argv[1], int((sys.argv + [''] * 3)[2] or 6), int((sys.argv + [''] * 4)[3] or 4)
rig = ReviewRig('review-send-' + provider)
rig.start()
try:
    ids = [rig.launch(provider, 'SAY ready-word') for _ in range(wide)]
    for id in ids: rig.has(id, 'ready-word', 100); rig.settled(id)
    bad = []
    def go(w):
        for n in range(rounds):
            tag = 'r%dx%d' % (w, n); late = [0, 0, 3.6, 5][n % 4]; slow = [0, 2, 1, 2][n % 4]
            line = lambda: 'LATE %s\nSLOW %s\nSAY %s' % (late, slow, ' '.join('%s-%d' % (tag, i) for i in range(20)))
            t = time.time(); p = rig.cli('send', ids[w], line(), '--wait', timeout=110); out = p.stdout + p.stderr
            ok = p.returncode == 0 and '%s-0 ' % tag in out and '%s-19' % tag in out
            if not ok: bad.append((tag, late, slow, p.returncode, round(time.time() - t, 1), out[-300:])); rig.has(ids[w], '%s-19' % tag, 30); rig.settled(ids[w])
    burn = [subprocess.Popen(['python3', '-c', 'while 1: pass']) for _ in range(5)]
    try:
        with cf.ThreadPoolExecutor(wide) as ex: list(ex.map(go, range(wide)))
    finally: [b.kill() for b in burn]
    check('%s: %d of %d sends gave the whole reply of their turn' % (provider, rounds * wide - len(bad), rounds * wide), not bad, bad)
finally: rig.close()
