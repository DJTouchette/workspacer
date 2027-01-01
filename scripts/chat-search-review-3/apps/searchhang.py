"""Does a search hang while a stopped Claude session's subagent files appear? 6 rounds: write 4 such files (600 to 2,600 messages), then search at once and again and again; the slowest answer of each round.
Run: COV_ROOTS=.. python3 searchhang.py <tag>"""
from al import *
src = open(os.path.dirname(os.path.abspath(__file__)) + '/sub_same.py').read()
rig, ids = world('hang-' + sys.argv[1], {'s%d' % i: texts('s%d' % i, 300) for i in range(6)}, live=())
exec(src[src.index('SAMEK ='):src.index('try:')])
try:
    for c in ids:
        main = glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % ids[c])[0]; base = next(r for r in map(json.loads, open(main)) if r.get('type') == 'user')
        for n, v in SAMEK.items(): kid(n, *v)
        t0 = time.time(); slow = []; bad = []
        while time.time() < t0 + 12:
            t = time.time()
            try: r = rig.bus('sessions.search', {'query': WORDS['kida']})
            except Exception as e: bad.append((round(t - t0, 1), str(e)[:90])); r = {}
            slow.append(round(time.time() - t, 2)); time.sleep(.1)
        print(c, 'searches', len(slow), 'slowest', max(slow), 'found in this chat', sum(h['session_id'] == ids[c] for h in r.get('results', [])), r.get('incomplete'), 'errors', bad, flush=True)
finally: rig.close()
