"""A match that was taken back by a revert (Codex) is not found any more, and opening it from an old list in each way says what? Run: COV_ROOTS=.. python3 revert_list.py"""
from al import *
rig = Rig('revert-list'); rig.start(); ui = None
try:
    id = rig.launch('codex', 'SAY live codex begins'); rig.has(id, 'live codex begins', 60)
    for i in range(12): rig.settled(id); rig.say(id, 'ask%dz\nSAY tell%dz' % (i, i)); rig.has(id, 'tell%dz' % i, 20)
    ui = T(rig, 150, 40); ui.start()
    for cut, w in ((8, 'tell10z'), (4, 'tell6z')):
        m = next(i for i in rig.items(id) if i['kind'] == 'user_message' and str(i.get('text')).startswith('ask%dz' % cut)); rig.settled(id)
        ui.find(w); print(w, 'listed', w in '\n'.join(ui.list.splitlines()[4:9])); rig.bus('sessions.revert', {'sessionId': id, 'userMessageId': m.get('uuid')}); time.sleep(1.5); b = ui.go(2)[0]; print('   opened from the old list:', [x for x in b[2:] if x][-6:], '|', ui.screen().splitlines()[0].strip()[:110])
        print('   found now:', len(rig.bus('sessions.search', {'query': w})['results'])); ui.find(w); print('   listed now', w in '\n'.join(ui.list.splitlines()[4:9]))
finally:
    if ui: ui.close()
    rig.close()
