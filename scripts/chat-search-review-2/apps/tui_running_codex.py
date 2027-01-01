"""wks-tui: the same with the real Codex: a chat of 260 turns (over one page of 400) that works for 25 s (a tool a second); an old message is opened while it works. Does it stay?
Run: COV_ROOTS=.. python3 tui_running_codex.py <tag>"""
from al import *
tag = sys.argv[1]; rig = Rig('tui-rc-' + tag); rig.start(); good = []; ui = None
try:
    id = rig.launch('codex', 'SAY live codex begins'); rig.has(id, 'live codex begins', 60)
    for i in range(260): rig.settled(id); rig.say(id, 'ask%dz\nSAY tell%dz' % (i, i)); rig.has(id, 'tell%dz' % i, 20)
    print('items', len(rig.items(id)), flush=True); rig.settled(id)
    ui = T(rig, 150, 40); ui.start()
    for rnd, k in enumerate((3, 100, 200, 30, 150, 60)):
        rig.say(id, '\n'.join(['TOOL sleep 1'] * 20 + ['SAY finished%dz' % rnd])); time.sleep(2.5)
        w = 'tell%dz' % k; ui.find(w); ui.keys('Enter', pause=0); t = time.time(); seen = []
        while time.time() < t + 26:
            b = ui.body(); tops = re.findall(r'(?:tell|ask)\d+z', '\n'.join(b))[:1]; on = any(l.strip() == w for l in b)
            if not seen or seen[-1][2:] != (tops, on): seen.append((round(time.time() - t, 1), rig.row(id).get('mode'), tops, on))
            time.sleep(.3)
        good.append(seen[-1][3]); print('ok  ' if good[-1] else 'FAIL', w, seen, flush=True); rig.settled(id, 60)
    print(tag, 'good', sum(good), 'of', len(good))
finally:
    if ui: ui.close()
    rig.close()
