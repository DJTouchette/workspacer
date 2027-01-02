#!/usr/bin/env python3
"""N short messages that Claude takes as one prompt; the engine is killed (-9) the moment the first of their records is gone from state.db (its unsent table is
polled without a pause). After the start each is in the chat once, and nothing says that one is missing.   onebyone.py [N=8] [tries=15] [equal] [at=1: when so many are gone] [begun: when the first is marked as begun, and 0 to 50 ms after]"""
from lib import *
nums = [int(x) for x in sys.argv[1:] if x.isdigit()]; N = (nums + [8])[0]; tries = (nums + [8, 15])[1] if len(nums) > 1 else 15; equal = 'equal' in sys.argv; begun = 'begun' in sys.argv; gone = int(next((x[3:] for x in sys.argv if x.startswith('at=')), 1))
rig = ERig('onebyone-%d%s%s-%d' % (N, '-equal' * equal, '-begun' * begun, gone), retries=3)
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); rig.watch(s.id); s.turn(check=False); time.sleep(1); hit = 0; cols = None
    for n in range(tries):
        w, t = s.prompt(['WAIT 3']); rig.say(s.id, t); time.sleep(.8); texts = ['go on'] * N if equal else ['try%02d-%s' % (n, 'abcdefghijkl'[i]) for i in range(N)]
        c0 = [str(x) for k, x in rig.chat(s.id) if 'user' in k]
        for x in texts: rig.say(s.id, x)
        db = sqlite3.connect('file:%s/data/state.db?mode=ro' % rig.root, uri=True, isolation_level=None); q = lambda: db.execute('select count(*) from unsent where session_id=?', (s.id,)).fetchone()[0]
        steps = lambda: dict(db.execute('select step, count(*) from unsent where session_id=? group by step', (s.id,)).fetchall()); full = q(); end = time.time() + 25; seen = []
        while begun and time.time() < end:
            k = steps()
            if not seen or seen[-1] != k: seen.append(k)
            if k.get(3): time.sleep((0, 0, .002, .005, .01, .02, .05)[n % 7]); break
        while not begun and time.time() < end:
            k = q()
            if not seen or seen[-1] != k: seen.append(k)
            if k <= full - gone: break
        rig.serve.kill(); rig.serve.wait(); rig.ws = None; left = q(); db.close(); hit += 0 < left < full
        time.sleep(1); rig.start(); time.sleep(9); users = [str(x) for k, x in rig.chat(s.id) if 'user' in k][len(c0):]; notes = [str(x) for k, x in rig.chat(s.id) if re.search(r'Claude (may not have got|did not get|stopped before)', str(x))]
        prompts = [r for r in rig.last_rows(10 ** 6) if ('"go on' if equal else 'try%02d-a' % n) in r and '"type":"user"' in r]; joined = ''.join(users); each = [joined.count(x) for x in (['go on'] if equal else texts)]; ok = each == ([N] if equal else [1] * N) and not notes
        print('%-4s %2d: records %d, then %s, %d left at the kill; the chat has each %s times in %d items; notices %s; prompts of Claude %d' % ('ok' if ok else 'FAIL', n, full, seen, left, each, len(users), notes, len(prompts)), flush=True)
        if not ok: FAILS.append('%d' % n); print('      ', [u[:120] for u in users])
        until(lambda: rig.row(s.id).get('mode') == 'input', 20)
        if notes: break                                       # a notice stays: later tries could not be told from it
    print('   killed between two of them: %d of %d' % (hit, n + 1))
finally: finish(rig, 'onebyone ' + ' '.join(sys.argv[1:]))
