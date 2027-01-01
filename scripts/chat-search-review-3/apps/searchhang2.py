"""The exact start of sub_same.py (where one sessions.search timed out once), in fresh homes; says which search hung, and whether the engine itself answers.
Run: COV_ROOTS=.. python3 searchhang2.py <tag> <rounds>"""
from al import *
src = open(os.path.dirname(os.path.abspath(__file__)) + '/sub_same.py').read()
for rnd in range(int(sys.argv[2])):
    rig, ids = world('hang2-%s%d' % (sys.argv[1], rnd), {'alfa': texts('alfa', 300)}, live=()); worst = []
    main = glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % ids['alfa'])[0]; base = next(r for r in map(json.loads, open(main)) if r.get('type') == 'user')
    try:
        exec(src[src.index('SAMEK ='):src.index('try:')])
        for n, v in SAMEK.items(): kid(n, *v)
        time.sleep(1); t = time.time(); rig.http('GET', '/search?q=kida'); print('first', round(time.time() - t, 2), 'indexed', o.until_indexed(rig, 40), flush=True)
        for i in range(25):
            for w in WORDS:
                t = time.time()
                try: rig.bus('sessions.search', {'query': WORDS[w]})
                except Exception as e:
                    print('   HUNG', rnd, i, w, round(time.time() - t, 1), str(e)[:100]); t = time.time()
                    try: print('   engine itself:', rig.http('GET', '/search?q=kida', timeout=100)[0], round(time.time() - t, 1), '| health', rig.http('GET', '/health')[0])
                    except Exception as e: print('   engine itself:', e)
                    print(open(rig.root + '/serve.log').read()[-1500:])
                worst.append(round(time.time() - t, 2))
        print(rnd, 'searches', len(worst), 'slowest', max(worst), flush=True)
    finally: rig.close()
