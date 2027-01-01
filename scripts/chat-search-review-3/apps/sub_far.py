"""wks-native: a subagent's chat of 2,600 messages (the app holds the last 2,000 rows): the same words 100, 1300 and 2500 back. Next/previous in the find bar, and the match that is not held.
Run: COV_ROOTS=.. python3 sub_far.py <tag>"""
from al import *
src = open(os.path.dirname(os.path.abspath(__file__)) + '/sub_same.py').read(); tag = sys.argv[1]
rig, ids = world('far-' + tag, {'alfa': texts('alfa', 300)}, live=()); main = glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % ids['alfa'])[0]; base = next(r for r in map(json.loads, open(main)) if r.get('type') == 'user')
exec(src[src.index('SAMEK ='):src.index('try:')]); kid('kidd', *SAMEK['kidd']); app = App(rig, name='far' + tag)
def see(what):
    t = app.text('far-%s-%s' % (tag, what.replace(' ', '-')), app.CHAT); print('%-34s' % what, 'bar', re.findall(r'(\d+) ?[o0]f ?(\d+)', t), 'rows', re.findall(r'kidd\s?(\d+)', t)[1:4], '| says:', [l for l in t.splitlines() if re.search('loaded|too far|not |found|Only', l)][:4], flush=True)
try:
    time.sleep(1); until(lambda: len(rig.bus('sessions.search', {'query': 'herons'})['results']) == 3, 40); time.sleep(5); app.start()
    for rnd in (1, 2):
        app.find('far herons call', down=0); app.keys('Return', pause=6); see('%d first hit (100)' % rnd)
        for k in ('Return', 'Return', 'shift+Return'): app.keys(k, pause=2); see('%d %s after 2 s' % (rnd, k)); time.sleep(5); see('%d %s after 7 s' % (rnd, k))
        app.find('far herons call', down=2); app.keys('Return', pause=6); see('%d third hit (2500)' % rnd)
        app.find('far herons call', down=1); app.keys('Return', pause=6); see('%d second hit (1300)' % rnd)
    app.find('kidd2400q'); app.keys('Return', pause=6); see('words said once, 2400')
finally: app.close(); rig.close()
