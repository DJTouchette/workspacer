"""The same words four times in a chat on a linked machine: each match opens its own message, in wks-tui and wks-native; then the chat is deleted on that machine and opened from the old list.
Run: COV_ROOTS=.. python3 linked_same.py tui|native"""
from al import *; import linked_lib as L
which = sys.argv[1]; pair = L.Pair('same-' + which); a, b = pair.a, pair.b; ui = None; good = []
try:
    pair.start(); id = b.launch('codex', 'SAY far begins'); b.has(id, 'far begins', 60)
    for i in range(40): b.settled(id); t = 'twice said here' if i in (5, 15, 25) else 'plain%dz' % i; b.say(id, 'ask%dz\nSAY %s' % (i, t)); until(lambda: len(b.items(id)) >= 4 + 2 * i, 20, .1)
    b.settled(id); b.end(id); time.sleep(2); o.until_indexed(b, 20)
    hits = b.bus('sessions.search', {'query': '"twice said here"', 'limit': 50})['results']; its = b.http('GET', '/sessions/%s/conversation?limit=500' % id)[1]
    ui = (T(a, 150, 40) if which == 'tui' else App(a, name='far')); ui.start(); time.sleep(2)
    for i, h in enumerate(hits):
        k = its['item_ids'].index(h['item']); nxt = next(re.findall(r'(?:ask|plain)\d+z', x['text'])[0] for x in its['items'][k + (h['kind'] == 'user'):] if re.findall(r'(?:ask|plain)\d+z', x.get('text', '')) )
        ui.find('"twice said here"', **{'nth' if which == 'tui' else 'down': i})
        if which == 'tui': s = '\n'.join(ui.go(3)[0])
        else: ui.keys('Return', pause=6); s = ui.text('far%d' % i, ui.CHAT)
        seen = re.findall(r'(?:ask|plain)\s?\d+', s); ok = nxt[:-1] in seen[:2]; good.append(ok); print('ok  ' if ok else 'FAIL', i, h['kind'], h['item'], 'next', nxt, 'seen', seen[:4], flush=True)
    ui.find('plain30z'); b.bus('sessions.forget', {'sessionId': id}); time.sleep(.5)
    if which == 'tui': s = '\n'.join(ui.go(1)) if 0 else (ui.keys('Enter', pause=1.2), ui.screen())[1]
    else: ui.keys('Return', pause=6); s = ui.text('far-deleted')
    print('deleted there: told', 'deleted' in s, [l for l in s.splitlines() if 'delet' in l or 'no messages' in l or 'resum' in l][:4]); print(which, 'good', sum(good), 'of', len(good))
finally:
    if ui: ui.close()
    pair.close()
