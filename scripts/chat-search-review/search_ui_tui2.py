from search_ui_tui import *
rig, ids = make('ui-tui2', subagent=False)
def first(s): return [l[34:95].strip() for l in s.splitlines()[3:9] if len(l) > 40 and l[34:].strip(' │')]
try:
    for round_, seq in enumerate([['number1200x'], ['walrusthirtythreehx', 'number1200x'], ['number1200x', 'number700x', 'number2000x', 'number90x', 'number1000x'], ['walrustenx', 'number40x', 'number60x', 'number600x', 'number11x', 'number111x']]):
        t = T(rig, 150, 40, name='t%d' % round_); t.start()
        for q in seq:
            t.look(q); listed = near(t.list, q)[1:2]; s = t.go(.3); early = bool(near(s, q)); time.sleep(3); s = t.screen(); print(round_, q, 'listed', bool(listed), 'early', early, '->', 'OK' if near(s, q) else 'WRONG %s' % first(s), flush=True)
            if not near(s, q): t.save('tui2-%d-%s' % (round_, q))
        t.close()
finally:
    try: t.close()
    except Exception: pass
    rig.close()
