"""wks-native: matches opened in chats that work: a short codex chat and a long (3,400) resumed claude one. What is on screen over 20 s.
Run: COV_ROOTS=.. python3 native_running.py <tag>"""
from al import *
tag = sys.argv[1]; good = []
rig, ids = world('native-running-' + tag, {'alfa': texts('alfa', 3400)}); id = ids['alfa']; live = ids['codex']; app = App(rig, name='run' + tag)
def run(c, q, rnd, want):
    rig.settled(c); rig.say(c, 'work %d\n' % rnd + '\n'.join(['TOOL sleep 1; echo t%d' % i for i in range(14)] + ['SAY finished%dz' % rnd])); time.sleep(1.5)
    app.find(q); listed = app.list.count(q[:-1]) + len(re.findall('MESSAGES', app.list)); app.keys('Return', pause=0); t = time.time(); seen = []
    while time.time() < t + 25 or len(seen) < 2 and time.time() < t + 60:
        m = rig.row(c).get('mode'); s = app.text(None, app.CHAT); hit = re.findall(want, s)[:5]
        if not seen or seen[-1][2] != hit: seen.append((round(time.time() - t, 1), m, hit))
        time.sleep(.3)
    time.sleep(4); seen.append((round(time.time() - t, 1), 'end', re.findall(want, app.text(None, app.CHAT))[:5])); app.shot('nrun-%s-%d' % (tag, rnd)); return listed, seen
try:
    rig.launch('claude', 'SAY resumed fine', cwd=rig.project + '/alfa', resume=id); rig.has(id, 'resumed fine', 40)
    for i in range(25): rig.settled(live); rig.say(live, 'ask%dz\nSAY tell%dz' % (i, i)); rig.has(live, 'tell%dz' % i, 20)
    app.start(); n = 0
    for c, q in ((live, 'tell3z'), (id, 'alfa2901q'), (live, 'ask9z'), (id, 'alfa1501q'), (id, 'alfa3201q'), (live, 'tell3z'), (id, 'alfa250q')):
        n += 1; k = int(re.findall(r'\d+', q)[0]); l, seen = run(c, q, n, r'(?:tell|ask|alfa)\s?\d+|finished\d+')
        near = {'alfa%d' % j for j in (k - 1, k - 2)} if 'alfa' in q else {'ask%d' % (k + 1), 'tell%d' % (k + 1)}
        ok = bool(near & {x.replace(' ', '') for x in seen[-1][2]}); good.append(ok); print('ok  ' if ok else 'FAIL', q, 'listed', l, seen, flush=True)
    print(tag, 'good', sum(good), 'of', len(good))
finally: app.close(); rig.close()
