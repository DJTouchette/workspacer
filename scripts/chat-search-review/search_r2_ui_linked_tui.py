"""wks-tui: odd words, a long wrapped message, markup, a repeated message, typing on, deleted chat, linked machine on and off."""
import re, linked_lib as L
from search_ui_tui import *
pair = L.Pair('r2ui-ltui'); a, b = pair.a, pair.b; t = None
try:
    pair.start()
    far = b.launch('codex', 'SAY the distant narwhal'); gone = b.launch('claude', 'SAY the stopped narwhal two')
    live = a.launch('codex', 'SAY begin'); dead = a.launch('codex', 'SAY doomed narwhal three')
    for r, i, w in ((b, far, 'distant'), (b, gone, 'stopped'), (a, live, 'begin'), (a, dead, 'doomed')): assert r.has(i, w, 40)
    b.settled(gone); b.end(gone); a.settled(dead); a.end(dead)
    lines = ['Straße und café', '東京タワーへ行く', 'ﬁnal oﬃce', 'emoji 👩‍👩‍👧 family', 'see **bold otter** and `code mango` here', 'word ' * 400 + 'needledeep ' + 'word ' * 300, 'yes go on', 'between', 'yes go on', 'after that'] + ['pad%d' % n for n in range(14)]
    for n, x in enumerate(lines): a.settled(live); a.say(live, 'q%d\nSAY %s' % (n, x)); a.has(live, x.split('*')[0].strip()[:20], 20); 
    a.settled(live); time.sleep(1); o.until_indexed(a, 15)
    t = T(a, 150, 40); t.start()
    for q, n, w in (('strasse', 0, 'Straße'), ('CAFE', 0, 'café'), ('タワー', 0, '東京'), ('office', 0, 'ce'), ('👩‍👩‍👧', 0, 'family'), ('"bold otter" mango', 0, 'bold otter'), ('needledeep', 0, 'needledeep'), ('distant narwhal', 0, 'distant'), ('stopped narwhal', 0, 'stopped')):
        t.look(q, 1.6, n); hit = t.list.splitlines()[4][34:120].strip(); s = t.go(2); body = '\n'.join(l[33:] for l in s.splitlines()[2:-3]); m = near(body, w); print(repr(q), '|', hit, '->', 'OK' if m else 'WRONG', m[:2], flush=True); t.save('tui4-' + re.sub(r'\W', '', q))
    t.look('"yes go on"', 1); print([l[34:110].strip() for l in t.list.splitlines()[4:8]])
    for k in (0, 1, 2):
        t.look('"yes go on"', 1, k); s = t.go(1.5); print('repeat', k, [l[34:70].strip(' │') for l in s.splitlines()[3:16] if l[34:].strip(' │')][:7])
    t.look('narwhal three', 1); a.bus('sessions.forget', {'sessionId': dead}); time.sleep(.5); s = t.go(2); print('deleted:', trim(s)[:700])
    b.kill(); time.sleep(2); t.look('narwhal', 4); print(trim(t.list)[:900]); t.save('tui4-off')
finally:
    if t: t.close()
    pair.close()
