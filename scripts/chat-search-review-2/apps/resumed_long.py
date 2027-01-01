"""A long stopped chat (3,400) is resumed and works (tool calls for 25 s, messages arrive); matches far back are opened in it while it runs, and must stay when it goes on, ends its turn and is stopped. wks-tui and wks-native.
Run: COV_ROOTS=.. python3 resumed_long.py tui|native"""
from al import *
which = sys.argv[1]; good = []
def res(ok, *what): good.append(bool(ok)); print('ok  ' if ok else 'FAIL', *what, flush=True)
rig, ids = world('resumed-' + which, {'alfa': texts('alfa', 3400)}, live=()); id = ids['alfa']; ui = None
def go(w):
    if which == 'tui': ui.find(w); ui.keys('Enter', pause=0)
    else: ui.find(w); ui.keys('Return', pause=0)
def shown():
    if which == 'tui': return ui.numbers(ui.body())[:3]
    return [a + b + 'q' for a, b in re.findall(r'(alfa)\s?(\d+)', ui.text(None, (325, 100, 925, 700)))][:3]
def near(k, got): return bool({'alfa%dq' % j for j in (k, k - 1, k - 2)} & set(got))
try:
    rig.launch('claude', 'SAY resumed fine', cwd=rig.project + '/alfa', resume=id); print('resumed', rig.has(id, 'resumed fine', 40), len(rig.items(id)))
    ui = (T(rig, 150, 40) if which == 'tui' else App(rig, name='resumed')); ui.start(); rig.settled(id)
    for rnd, k in enumerate((2901, 1501, 3201, 801)):
        rig.say(id, 'work %d\n' % rnd + '\n'.join(['TOOL sleep 1; echo t%d' % i for i in range(12)] + ['SAY finished%dz' % rnd])); time.sleep(2)
        go('alfa%dq' % k); time.sleep(4); a = shown(); mode = rig.row(id).get('mode'); done = rig.has(id, 'finished%dz' % rnd, 60); time.sleep(3); b = shown()
        res(near(k, a) and near(k, b), 'round', rnd, 'match', k, 'mode when opened', mode, 'done', done, '| while it runs', a, '| after the turn', b)
    rig.end(id); time.sleep(4); c = shown(); res(near(k, c), 'after it was stopped', c); rig.restart(hard=False); time.sleep(8); c = shown(); res(near(k, c), 'after a hub restart', c)
    go('alfa3001q'); time.sleep(5); c = shown(); res(near(3001, c), 'match after the restart', c)
    print(which, 'good', sum(good), 'of', len(good))
finally:
    if ui: ui.close()
    rig.close()
