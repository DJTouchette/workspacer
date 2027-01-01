"""wks-tui, the reader's own hands after a match was opened, in a Codex chat of 430+ items that works fast: scroll up, scroll to the end, load older, resize, a second match while the first loads, leave and come back, revert.
Run: COV_ROOTS=.. python3 tui_hands.py <tag>"""
from al import *
tag = sys.argv[1]; rig = Rig('tui-hands-' + tag); rig.start(); good = []; ui = None; rnd = [0]
def res(ok, *what): good.append(bool(ok)); print('ok  ' if ok else 'FAIL', *what, flush=True)
def busy(n=60):
    rig.settled(id, 90); rnd[0] += 1; rig.say(id, '\n'.join(['TOOL true'] * n + ['SAY finished%dz' % rnd[0]])); time.sleep(1.2)
def tops(): return re.findall(r'((?:tell|ask)\d+z|finished\d+z|\$ true|true)', '\n'.join(ui.body()))[:2]
def rest(): return [l for l in ui.body()[2:] if l][:6]
def on(w): return any(l.strip() == w for l in ui.body())
def watch(sec):
    t = time.time(); seen = []
    while time.time() < t + sec:
        r = rest()
        if not seen or seen[-1][1] != r: seen.append((round(time.time() - t, 1), r))
        time.sleep(.2)
    return seen
try:
    id = rig.launch('codex', 'SAY live codex begins'); rig.has(id, 'live codex begins', 60)
    for i in range(215): rig.settled(id); rig.say(id, 'ask%dz\nSAY tell%dz' % (i, i)); rig.has(id, 'tell%dz' % i, 20)
    ui = T(rig, 150, 40); ui.start()
    for w in ('tell30z', 'tell100z', 'tell3z'):
        busy(); ui.find(w); ui.keys('Enter', pause=.5); ui.keys('9', 'k', pause=.05); time.sleep(.15); a = rest(); s = watch(9); res(s[-1][1] == a, 'scrolled 9 up at once after', w, 'then', a[:3], '| changes', [(t, r[:3]) for t, r in s[1:]])
    busy(); ui.find('tell60z'); ui.keys('Enter', pause=2.5); ui.keys('9', 'k', pause=.05); time.sleep(.15); a = rest(); s = watch(7); res(s[-1][1] == a, 'scrolled 9 up after 2.5 s', a[:3], [(t, r[:3]) for t, r in s[1:]])
    busy(); ui.find('tell60z'); ui.keys('Enter', pause=2); ui.keys(*'1234j', pause=.03); time.sleep(.3); a = rest(); rig.has(id, 'finished%dz' % rnd[0], 60); time.sleep(1.5); res(on('finished%dz' % rnd[0]), 'scrolled to the end: does it follow?', rest()[-2:])
    busy(); ui.find('tell60z'); ui.keys('Enter', pause=1.5); ui.keys(*'999k', pause=.03); time.sleep(.1); ui.keys('k', pause=2.5); a = rest(); ui.keys('1', '5', 'k', pause=.05); time.sleep(.2); b = rest(); s = watch(6); res(s[-1][1] == b and a, 'older loaded at the top while it works', a[:3], '->', b[:3], [(t, r[:3]) for t, r in s[1:]])
    for w, idle in (('tell70z', False), ('tell120z', True)):
        if idle: rig.settled(id, 60)
        else: busy()
        ui.find(w); ui.keys('Enter', pause=1.5); ui.tmux('set', '-g', 'window-size', 'manual'); ui.tmux('resize-window', '-x', '90', '-y', '30'); time.sleep(1.5); a = on(w); r1 = rest(); ui.tmux('resize-window', '-x', '150', '-y', '40'); time.sleep(4); res(a and on(w), 'resized to 90x30 and back', 'idle' if idle else 'busy', w, 'seen narrow', a, 'seen after', on(w), r1[:3], rest()[:3])
    for a_, b_ in (('tell20z', 'tell150z'), ('tell150z', 'tell10z'), ('tell5z', 'tell6z')):
        busy(); ui.find(a_); ui.keys('Enter', pause=0); ui.keys('Space', '/', pause=.03); ui.type(b_, .6); ui.keys('Enter', pause=4); res(on(b_) and not ui.search_open(), 'second match', b_, 'while', a_, 'loads', rest()[:4])
    rig.settled(id, 60); ui.find('tell40z'); ui.keys('Enter', pause=2); [ui.keys('Escape', pause=.1) for _ in range(2)]; time.sleep(.5); ui.keys('g', pause=.1); ui.keys('j', 'Enter', pause=1.5); last = rest(); print('    left and opened from the list:', last[-3:]); rig.say(id, 'SAY comeback7z'); rig.has(id, 'comeback7z', 20); time.sleep(1.5); res(on('comeback7z'), 'after coming back it follows', rest()[-3:])
    # reverted: the message that is open is taken back; then one that is not
    users = [i for i in rig.items(id) if i['kind'] == 'user_message']; cut = next(i for i in users if str(i.get('text')).startswith('ask110z'))
    ui.find('tell180z'); ui.keys('Enter', pause=2); a = rest(); print('    revert:', rig.bus('sessions.revert', {'sessionId': id, 'userMessageId': cut.get('uuid')})); time.sleep(3); print('    open tell180z, reverted to ask110z: items', len(rig.items(id)), a[:3], '->', rest()[:6], ui.screen().splitlines()[0].strip()[:100])
    ui.find('tell180z'); print('    found by the hub', len(rig.bus('sessions.search', {'query': 'tell180z'})['results']), 'listed still', 'tell180z' in '\n'.join(ui.list.splitlines()[4:10]))
    cut = next(i for i in [i for i in rig.items(id) if i['kind'] == 'user_message'] if str(i.get('text')).startswith('ask100z')); ui.find('tell50z'); ui.keys('Enter', pause=2); a = rest(); rig.bus('sessions.revert', {'sessionId': id, 'userMessageId': cut.get('uuid')}); time.sleep(3); res(on('tell50z'), 'a later part reverted: the open match stays', a[:3], rest()[:3])
    print(tag, 'good', sum(good), 'of', len(good))
finally:
    if ui: ui.close()
    rig.close()
