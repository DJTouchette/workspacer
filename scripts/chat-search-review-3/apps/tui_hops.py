"""M1+M2 in wks-tui: 16+ openings in a row over two long chats, with and without Esc before; each must show the chosen message near the top and stay.
Run: COV_ROOTS=.. python3 tui_hops.py <tag> <messages in the long chat> [seed]"""
from al import *
tag, n = sys.argv[1], int(sys.argv[2]); random.seed(int(sys.argv[3]) if len(sys.argv) > 3 else 1)
rig, ids = world('tui-hops-' + tag, {'alfa': texts('alfa', n), 'beta': texts('beta', 1500)}); t = None; good = bad = 0
try:
    t = T(rig, 150, 40); t.start()
    far = [k for k in (90, 300 + 9, 1000 + 3, 2000, 3300, 4990, 5010, 7000, n - 1, n) if k <= n]
    hops = [('alfa', k) for k in far] + [('beta', k) for k in (5, 400, 1499, 1200)] + [('alfa', k) for k in random.sample([k for k in range(1, n) if k not in SAME], 24 - 4 - len(far) - 2)]
    random.shuffle(hops); hops = hops[:1] + hops; hops += [hops[0]]
    for i, (c, k) in enumerate(hops):
        esc = i % 3 != 1; want = '%s%dq' % (c, k)
        t.find(want, esc=esc); listed = want in '\n'.join(t.list.splitlines()[4:10])
        seen = t.go(.4, 2, 5); tops = [t.numbers(b)[:1] for b in seen]
        row = next((r for r, l in enumerate(seen[-1]) if want in l), None); ok = listed and row is not None and (row < 8 or k < 20)
        good += ok; bad += not ok
        print('ok  ' if ok else 'FAIL', i, 'esc' if esc else 'stay', want, 'listed', listed, 'tops', tops, 'row', row, '' if ok else trim(t.screen())[-700:], flush=True)
    # the same words: each of the matches, by item
    hits = rig.bus('sessions.search', {'query': 'rerun otter', 'limit': 100})['results']; print(len(hits), 'otter hits', [(h['session_id'] == ids['alfa'], h['seq'], h.get('item')) for h in hits])
    for i in range(len(hits)):
        h = hits[i]; c = 'alfa' if h['session_id'] == ids['alfa'] else 'beta'; m = n if c == 'alfa' else 1500
        t.find('rerun otter', i, esc=i % 2 == 0); b = t.go(4)[0]; rows_ = [x for x in b if x and not re.match(r'^(You|Claude|User|Assistant|claude|you|●|▌|❯)?$', x)][:6]
        its = rig.http('GET', '/sessions/%s/conversation?limit=20000' % h['session_id'])[1]; at = its['item_ids'].index(h['item']); after = [x.get('text') for x in its['items'][at:at + 4]]
        joined = ' '.join(rows_); nxt = next((a for a in after if 'otter' not in a), None)
        near = t.numbers(b, c)[:1]; prev = [x.get('text') for x in its['items'][max(0, at - 4):at]]
        ok = nxt is not None and after[0].startswith('please') and nxt.split()[0] in near + [x for x in t.numbers(b, c)[:3]]
        good += ok; bad += not ok
        print('ok  ' if ok else 'FAIL', 'otter', i, c, 'seq', h['seq'], 'item says', after[:2], 'then', nxt, '| shown', rows_, flush=True)
    print(tag, 'good', good, 'bad', bad)
finally:
    if t: t.close()
    rig.close()
