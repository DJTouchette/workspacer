"""Fresh home, one stopped Claude chat, then subagents' files appear. Per word: when it is found, and what the answers said until then (silent = no result and no `incomplete`).
Run: COV_ROOTS=.. python3 searchfirst.py <tag> <rounds>"""
from al import *
src = open(os.path.dirname(os.path.abspath(__file__)) + '/sub_same.py').read()
for rnd in range(int(sys.argv[2])):
    rig, ids = world('first-%s%d' % (sys.argv[1], rnd), {'alfa': texts('alfa', 300)}, live=())
    main = glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % ids['alfa'])[0]; base = next(r for r in map(json.loads, open(main)) if r.get('type') == 'user')
    try:
        exec(src[src.index('SAMEK ='):src.index('try:')])
        t0 = time.time(); [kid(n, *v) for n, v in SAMEK.items()]; written = round(time.time() - t0, 1); time.sleep(1); rig.http('GET', '/search?q=kida'); o.until_indexed(rig, 40); ready = round(time.time() - t0, 1)
        found = {}; silent = {}; log = []; n = 0
        while time.time() < t0 + 60 and len(found) < 5:
            for w in WORDS:
                if w in found: continue
                t = time.time(); r = rig.bus('sessions.search', {'query': WORDS[w], 'limit': 50}); n += 1; s = (w, len(r['results']), json.dumps(r.get('incomplete')))
                if len(r['results']) == 3: found[w] = round(time.time() - t0, 1)
                elif not r.get('incomplete'): silent[w] = (round(t - t0, 1)); silent.setdefault(w + ' from', round(t - t0, 1))
                if s not in [x[1] for x in log]: log.append((round(t - t0, 1), s))
            time.sleep(.1)
        print(rnd, 'written', written, 'ready', ready, 'found at', found, 'last silent miss at', silent, log[:8] if silent else '', flush=True)
    finally: rig.close()
