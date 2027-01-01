"""wks-tui: a match in a long chat (3,400) that is resumed and works. What is at the top, every 0.25 s for 20 s, as items arrive; then after the turn.
Run: COV_ROOTS=.. python3 tui_running.py <tag> [control]   control: nothing is running"""
from al import *
tag = sys.argv[1]; control = len(sys.argv) > 2; good = []
rig, ids = world('tui-running-' + tag, {'alfa': texts('alfa', 3400)}, live=()); id = ids['alfa']; ui = None
try:
    if not control: rig.launch('claude', 'SAY resumed fine', cwd=rig.project + '/alfa', resume=id); rig.has(id, 'resumed fine', 40)
    for rnd, k in enumerate((2901, 1501, 702+7, 3201, 801, 1201, 250)):
        ui = T(rig, 150, 40, name='r%d' % rnd); ui.start()
        if not control: rig.settled(id); rig.say(id, 'work %d\n' % rnd + '\n'.join(['TOOL sleep 1; echo t%d' % i for i in range(10)] + ['SAY finished%dz' % rnd])); time.sleep(1.5)
        ui.find('alfa%dq' % k); ui.keys('Enter', pause=0); t = time.time(); seen = []
        while time.time() < t + 16:
            n = ui.numbers(ui.body())[:1]; w = 'alfa%dq' % k in '\n'.join(ui.body())
            if not seen or seen[-1][1:] != (n, w): seen.append((round(time.time() - t, 1), n, w))
            time.sleep(.2)
        good.append(seen[-1][2]); print('ok  ' if good[-1] else 'FAIL', 'match', k, 'changes of (s, top, match on screen):', seen, 'items', len(rig.http('GET', '/sessions/%s/conversation?limit=20000' % id)[1]['items']), flush=True)
        ui.close(); ui = None
    print(tag, 'good', sum(good), 'of', len(good))
finally:
    if ui: ui.close()
    rig.close()
