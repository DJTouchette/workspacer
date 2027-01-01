"""wks-native, the reader's own hands after a match was opened in a Codex chat that works fast: wheel up, to the end, a second match while the first loads, next/previous, leave and come back, revert.
Run: COV_ROOTS=.. python3 native_hands.py <tag>"""
from al import *
tag = sys.argv[1]; rig = Rig('native-hands-' + tag); rig.start(); good = []; app = None; rnd = [0]
def res(ok, *what): good.append(bool(ok)); print('ok  ' if ok else 'FAIL', *what, flush=True)
def busy(n=60): rig.settled(id, 90); rnd[0] += 1; rig.say(id, '\n'.join(['TOOL true'] * n + ['SAY finished%dz' % rnd[0]])); time.sleep(1)
def see(name=None): return [a + b for a, b in re.findall(r'(ask|tell|tel|finished)\s?(\d+)', app.text(name and 'nhand-%s-%s' % (tag, name), (325, 145, 925, 640)))]
def wheel(n, up=True): app.x('mousemove', 780, 450); [app.x('click', 4 if up else 5) for _ in range(n)]; time.sleep(.8)
def around(k, s): return any(int(re.findall(r'\d+', x)[0]) in (k, k + 1) for x in s[:4])
try:
    id = rig.launch('codex', 'SAY live codex begins'); rig.has(id, 'live codex begins', 60)
    for i in range(215): rig.settled(id); rig.say(id, 'ask%dz\nSAY tell%dz' % (i, i)); rig.has(id, 'tell%dz' % i, 20)
    app = App(rig, name='hands'); app.start()
    for k in (30, 100):
        busy(); app.find('tell%dz' % k); app.keys('Return', pause=2.5); a = see('open%d' % k); res(around(k, a), 'opened while it works', k, a[:5]); wheel(8); b = see(); time.sleep(7); c = see('wheel%d' % k); res(b[:3] == c[:3] and b != a, 'wheel up stays', b[:4], c[:4])
    busy(120); app.find('tell60z'); app.keys('Return', pause=2.5); wheel(400, False); rig.has(id, 'finished%dz' % rnd[0], 90); time.sleep(3); c = see('end'); res('finished%d' % rnd[0] in c, 'wheel to the end, then it follows', c[-4:])
    for a_, b_ in ((20, 150), (150, 10), (5, 6)):
        busy(); app.find('tell%dz' % a_); app.keys('Return', pause=0); app.keys('ctrl+k', pause=.3); app.type('tell%dz' % b_, 2); until(lambda: 'MESSAGES' in app.text(), 10); app.keys('Return', pause=4); c = see('second%d' % b_); res(around(b_, c), 'second match', b_, 'while', a_, 'loads', c[:5])
    rig.settled(id, 60); app.find('tell40z'); app.keys('Return', pause=3); app.keys('Escape', pause=.5); app.find('tell90z'); app.keys('Return', pause=3); c = see(); res(around(90, c), 'left with Esc, another', c[:4])
    users = [i for i in rig.items(id) if i['kind'] == 'user_message']; cut = next(i for i in users if str(i.get('text')).startswith('ask110z'))
    app.find('tell50z'); app.keys('Return', pause=3); a = see(); rig.bus('sessions.revert', {'sessionId': id, 'userMessageId': cut.get('uuid')}); time.sleep(4); c = see('revert-later'); res(around(50, c), 'a later part reverted: the open match stays', a[:4], c[:4])
    cut = next(i for i in rig.items(id) if i['kind'] == 'user_message' and str(i.get('text')).startswith('ask60z')); app.find('tell80z'); app.keys('Return', pause=3); a = see(); rig.bus('sessions.revert', {'sessionId': id, 'userMessageId': cut.get('uuid')}); time.sleep(4); c = see('revert-itself'); print('    the open match itself reverted:', a[:4], '->', c[:4], '| bar:', app.text(None, (560, 90, 440, 80)).replace('\n', ' | '))
    print(tag, 'good', sum(good), 'of', len(good))
finally:
    if app: app.close()
    rig.close()
