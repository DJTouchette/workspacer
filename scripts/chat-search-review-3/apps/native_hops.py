"""M3 in wks-native (Xvfb, OCR): openings in a row over two long chats, with and without Esc; the chosen message must be at the top and stay.
Run: COV_ROOTS=.. python3 native_hops.py <tag> <messages in the long chat> [seed] [openings]"""
from al import *
tag, n = sys.argv[1], int(sys.argv[2]); random.seed(int(sys.argv[3]) if len(sys.argv) > 3 else 1)
most = int(sys.argv[4]) if len(sys.argv) > 4 else 20


if __name__ == '__main__':
    rig, ids = world('native-hops-' + tag, {'alfa': texts('alfa', n), 'beta': texts('beta', 2600)}); app = App(rig, name=tag); good = bad = 0
    try:
        app.start()
        far = [k for k in (309, 1003, 2000, 2400, 2900, 3300, 1500, 4990, 5200, 9000, n - 1, n) if k <= n]
        hops = [('alfa', k) for k in far] + [('beta', k) for k in (5, 400, 2500, 1200)]
        hops += [('alfa', k) for k in random.sample([k for k in range(1, n) if k not in SAME], max(0, most - 1 - len(hops)))]; random.shuffle(hops); hops = hops[:most - 1]; hops += [hops[0]]
        for i, (c, k) in enumerate(hops):
            esc = i % 3 != 1; want = '%s%dq' % (c, k); app.find(want, esc); listed = len(re.findall(r'%s\s?%d' % (c, k), app.list)) > 1
            app.keys('Return', pause=0); seen = app.tops((.5, 2.5, 6)); 
            at = [next((j for j, x in enumerate(s) if x == (c, str(k))), None) for s in seen]
            # the find bar repeats the words itself: the chat must show neighbours too
            near = [{str(k - 1), str(k - 2), str(k + 1)} & {d for w, d in s if w == c} for s in seen]
            ok = at[-1] is not None and (bool(near[-1]) or k == 1); good += ok; bad += not ok
            print('ok  ' if ok else 'FAIL', i, 'esc' if esc else 'stay', want, 'listed', listed, 'seen', [s[:4] for s in seen], flush=True)
            if not ok: app.shot('nh-%s-%d' % (tag, i))
        print(tag, 'good', good, 'bad', bad)
    finally: app.close(); rig.close()
