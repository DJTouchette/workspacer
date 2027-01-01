"""Native: odd words, folded words, a deleted chat, a linked machine on and off."""
import re, linked_lib as L
from search_ui_native import *
pair = L.Pair('ui-native4'); a, b = pair.a, pair.b; app = None
try:
    pair.start()
    far = b.launch('codex', 'SAY the distant narwhal'); live = a.launch('codex', 'SAY begin'); dead = a.launch('codex', 'SAY doomed narwhal three')
    for r, i, w in ((b, far, 'distant'), (a, live, 'begin'), (a, dead, 'doomed')): assert r.has(i, w, 40)
    a.settled(dead); a.end(dead)
    for n, x in enumerate(['Straße und café', '東京タワーへ行く', 'ﬁnal oﬃce', 'see **bold otter** and `code mango` here', 'word ' * 900 + 'needledeep ' + 'word ' * 600, 'after that'] + ['pad%d' % n for n in range(12)]):
        a.settled(live); a.say(live, 'q%d\nSAY %s' % (n, x)); a.has(live, x.split('*')[0].strip()[:20], 20)
    a.settled(live); time.sleep(1); o.until_indexed(a, 15)
    app = App(a); app.start()
    for q in ('strasse', 'タワー', 'office', '"bold otter" mango', 'needledeep', 'distant narwhal'):
        app.look(q, 2.2, 'n4l-' + re.sub(r'\W', '', q)); app.keys('Return', pause=3); s = app.text('n4-' + re.sub(r'\W', '', q), app.CHAT); print(q, '->', [l for l in s.splitlines() if len(l) > 5][2:9], flush=True)
    app.look('doomed narwhal', 2.2); a.bus('sessions.forget', {'sessionId': dead}); app.keys('Return', pause=3); print('deleted', app.text('n4-deleted', app.CHAT).splitlines()[:14])
    b.kill(); time.sleep(3); print('off', [l for l in app.look('narwhal', 4, 'n4-off').splitlines() if re.search('earched|narwhal|match', l)])
finally:
    if app: app.close()
    pair.close()
