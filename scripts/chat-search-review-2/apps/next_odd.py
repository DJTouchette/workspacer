"""/m-next: notices for short queries, repeated words (each hit its own message), 15 hops over two chats, a running chat, new messages, subagent, first message, deleted from an old list.
Run: COV_ROOTS=.. python3 next_odd.py <tag>"""
import urllib.parse
from al import *; from search_ui_next import *
tag = sys.argv[1]; good = []
def res(ok, *what): good.append(bool(ok)); print('ok  ' if ok else 'FAIL', *what, flush=True)
alone = {1203: 'twin twin same', 1202: 'twin twin same', 1201: 'twin twin same', 1200: 'twin twin same'}
n = 1400; rig, ids = world('next-odd-' + tag, {'alfa': texts('alfa', n, alone=alone), 'beta': texts('beta', 300)}, cls=WebRig); b = Browser(rig)
AT = '''const e=[...document.querySelectorAll('.found')].pop(); if(!e) return null; const t=document.querySelector('[data-tx]').innerText; const r=e.getBoundingClientRect(); let p=e, s=e.innerText; for(let i=0;i<6&&p;i++){ if(p.nextElementSibling){ s+=' || '+p.nextElementSibling.innerText.slice(0,60); break;} p=p.parentElement;} return [s.slice(0,160), Math.round(r.top)]'''
try:
    live = ids['codex']
    for i in range(20): rig.settled(live); rig.say(live, 'ask%dz\nSAY tell%dz' % (i, i)); rig.has(live, 'tell%dz' % i, 20)
    p = N(b, init=WATCH)
    for q in ('a', '#', 'é', '#1', 'a a', '"', '猫', '🎉', 'ab', ' '):
        p.hash('#/'); time.sleep(.2); p.hash('#/history?q=' + urllib.parse.quote(q)); time.sleep(1.2); print('    short', repr(q), '|', p.text('.hnote') or '-', '| hits', p.eval('return document.querySelectorAll("[data-hit]").length'), flush=True)
    hops = [('alfa', k) for k in (90, 1300, 600, 1399, 1400, 5)] + [('beta', k) for k in (3, 290, 299)]; random.seed(2); random.shuffle(hops); hops += hops[:5]
    for c, k in hops:
        w = '%s%dq' % (c, k); h = p.search(w); g = p.land(0, 8); time.sleep(1.2); g2 = p.eval('const i=[...document.querySelectorAll("[data-tx] *")].filter(e=>!e.children.length&&e.textContent.includes(arg))[0]; return i && Math.round(i.getBoundingClientRect().top)', w)
        res(g[0] and w in g[0][0][0] and g2 is not None and 0 < g2 < 844, w, len(h), g[0][:1], 'later at y', g2, g[2])
    for q in ('rerun otter', '"twin twin same"'):
        hits = rig.bus('sessions.search', {'query': q, 'limit': 30})['results']; its = {i: rig.http('GET', '/sessions/%s/conversation?limit=20000' % i)[1] for i in {h['session_id'] for h in hits}}
        for i, h in enumerate(hits):
            p.search(q); g = p.land(i, 8); it = its[h['session_id']]; k = it['item_ids'].index(h['item']); follow = [x['text'] for x in it['items'][k:k + 3]]
            near = p.eval('''const t=[...document.querySelectorAll('[data-tx] .found')]; const all=document.querySelector('[data-tx]'); return window.__f.map(x=>x[0])''')
            top = p.eval('''return [...document.querySelectorAll('[data-tx] *')].filter(e=>!e.children.length&&e.textContent.trim()).map(e=>[e.textContent.trim().slice(0,30), Math.round(e.getBoundingClientRect().top)]).filter(x=>x[1]>40&&x[1]<700).slice(0,14)''')
            y = g[0][0][1] if g[0] else None
            after = [t for t, yy in top if y is not None and yy >= y - 2]
            print('    ', q, i, 'item+next', follow, '| at y', y, 'from there', after[:4], flush=True)
    rig.say(live, '\n'.join(['TOOL sleep 1'] * 12 + ['SAY stream is over']))
    for w in ('tell3z', 'ask15z', 'tell3z'):
        p.search(w); g = p.land(0, 8); time.sleep(1); y = p.eval('const i=[...document.querySelectorAll("[data-tx] *")].filter(e=>!e.children.length&&e.textContent.includes(arg))[0]; return i && Math.round(i.getBoundingClientRect().top)', w); res(g[0] and y and 0 < y < 844, 'running', w, y, rig.row(live)['mode'])
    rig.settled(live, 60)
    for w in ('opening alfa',): h = p.search(w); print('    ', h); g = p.land(0, 8); res(bool(g[0]), 'first message', g[0][:1], g[2])
    p.search('tell7z'); p.land(0); time.sleep(1); Y = 'const i=[...document.querySelectorAll("[data-tx] *")].filter(e=>!e.children.length&&e.textContent.includes("tell7z"))[0]; return i && Math.round(i.getBoundingClientRect().top)'
    y1 = p.eval(Y); rig.say(live, 'SAY arrives1z'); rig.has(live, 'arrives1z', 20); time.sleep(1.5); res(y1 == p.eval(Y), 'stays as a message arrives', y1, p.eval(Y))
    for c, w in (('beta', 'beta200q'), ('alfa', 'alfa100q')):
        if c == 'alfa': p.search(w); p.land(0); 
        p.search(w); rig.bus('sessions.forget', {'sessionId': ids[c]}); p.eval('document.querySelector("[data-hit]").click()'); time.sleep(3); s = p.text(); res('deleted' in s and 'Resume' not in s, 'deleted', c, s[:200].replace('\n', ' | ')); p.shot('next-deleted-' + c)
    print(p.said()); print(tag, 'good', sum(good), 'of', len(good))
finally: b.close(); rig.close()
