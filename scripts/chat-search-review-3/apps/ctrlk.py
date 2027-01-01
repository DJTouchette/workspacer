"""wks-native: after a match was opened: Escape, then Ctrl+K. Does the palette open? In a session's chat and in a subagent's, with the find bar used (Enter) or not.
Run: COV_ROOTS=.. python3 ctrlk.py <tag>"""
from al import *
src = open(os.path.dirname(os.path.abspath(__file__)) + '/sub_same.py').read(); tag = sys.argv[1]
rig, ids = world('ctrlk-' + tag, {'alfa': texts('alfa', 300)}, live=()); main = glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % ids['alfa'])[0]; base = next(r for r in map(json.loads, open(main)) if r.get('type') == 'user')
exec(src[src.index('SAMEK ='):src.index('try:')]); kid('kida', *SAMEK['kida']); app = App(rig, name='ck' + tag); tally = {}
def is_open(): return 'Enter open' in app.text(None, (317, 225, 620, 480))
try:
    time.sleep(1); until(lambda: rig.bus('sessions.search', {'query': 'otters'})['results'], 30); time.sleep(5); app.start()
    for i in range(24):
        kidq, used, gap = i % 2 == 0, i % 4 > 1, (.3, 2)[i % 8 > 3]; q = 'kida300q' if kidq else 'alfa200q'
        if not until(is_open, .5): app.keys('ctrl+k', pause=.5)
        if not until(is_open, 6): app.shot('ck-%s-%d-start' % (tag, i)); print(i, 'palette not there to begin with', app.text().replace('\n', ' | ')[-200:]); app.keys('Escape', pause=1); continue
        app.type(q, 1.5); until(lambda: 'MESSAGES' in app.text(), 20); app.keys('Return', pause=3)
        if used: app.keys('Return', pause=.6)
        app.keys('Escape', pause=gap); app.keys('ctrl+k', pause=.5); ok = bool(until(is_open, 8)); k = ('subagent' if kidq else 'session', 'find Enter' if used else '-', 'gap %s' % gap); tally.setdefault(k, []).append(ok)
        if not ok: app.shot('ck-%s-%d' % (tag, i)); app.keys('ctrl+k', pause=.5); print('FAIL', i, k, 'a second Ctrl+K opens it:', bool(until(is_open, 6)), flush=True)
    for k, v in sorted(tally.items()): print(k, 'opened', sum(v), 'of', len(v))
finally: app.close(); rig.close()
