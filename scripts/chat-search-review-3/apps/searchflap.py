"""Subagents' files appear beside a stopped Claude chat; then the same five searches again and again for 50 s (they are indexed meanwhile). After a chat was found once: does any answer lack it, and does it say so? Also how long until all are found.
Run: COV_ROOTS=.. python3 searchflap.py <tag> <rounds>"""
from al import *
src = open(os.path.dirname(os.path.abspath(__file__)) + '/sub_same.py').read(); R = int(sys.argv[2]); total = missing = told = 0
rig, ids = world('flap-' + sys.argv[1], {'s%d' % i: texts('s%d' % i, 300) for i in range(R)}, live=())
exec(src[src.index('SAMEK ='):src.index('try:')])
try:
    for c in ids:
        main = glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % ids[c])[0]; base = next(r for r in map(json.loads, open(main)) if r.get('type') == 'user')
        for n, v in SAMEK.items(): kid(n, *v)
        t0 = time.time(); seen = {}; out = []; n = 0
        while time.time() < t0 + 50:
            for w in WORDS:
                try: r = rig.bus('sessions.search', {'query': '"%s" %s' % (WORDS[w], ''), 'limit': 100})
                except Exception as e: out.append((round(time.time() - t0, 1), w, 'ERROR', str(e)[:80])); continue
                got = sum(h['session_id'] == ids[c] for h in r['results']); n += 1
                if got == 3: seen.setdefault(w, round(time.time() - t0, 1))
                elif w in seen: out.append((round(time.time() - t0, 1), w, got, r.get('incomplete'), r.get('truncated')))
            time.sleep(.05)
        total += n; missing += len(out); print(c, 'searches', n, 'all found after', max(seen.values(), default=None), 'of', len(seen), '| then lacking:', len(out), out[:8], flush=True)
    print('searches', total, 'lacking', missing)
finally: rig.close()
