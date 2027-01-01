from search_ui_next import *
import urllib.parse
rig, ids = make('ui-next2', cls=WebRig); b = Browser(rig)
try:
    p = N(b, init=WATCH)
    for q in ('walrustwentyfivehx', 'walrusthirtythreehx'):
        p.search(q); p.eval('window.__f=[];window.__n=[]; new MutationObserver(ms=>ms.forEach(m=>m.addedNodes.forEach(n=>{const t=(n.textContent||"").slice(0,200); if(/message|Opened|further/i.test(t)&&t.length<190) window.__n.push(t)}))).observe(document.body,{childList:true,subtree:true}); document.querySelector("[data-hit]").click()')
        t=time.time(); p.wait('return window.__f.length || window.__n.some(t=>/further|folded|any more|Could/.test(t))', 25); print(q, round(time.time()-t,1), p.eval('return [window.__f, window.__n.filter(t=>!/common/.test(t))]')); p.shot(q)
    # stale result list: deleted chat
    hits = p.search('walrusfivehx'); print('hits', len(hits))
    rig.bus('sessions.forget', {'sessionId': ids['long']}); time.sleep(1)
    p.eval('document.querySelector("[data-hit]").click()'); time.sleep(4); print('deleted:', p.text()[:300]); p.shot('deleted')
    # back: cached result list
    p.hash('#/history'); time.sleep(2); print('list after delete:', p.eval('return [...document.querySelectorAll("[data-hit]")].map(e=>e.innerText)'), p.text('[data-found]')[:200])
    # typing fast
    p.hash('#/'); time.sleep(.5); p.hash('#/history'); time.sleep(.5)
    for q in ('wa', 'her', 'heron', 'lemur'): p.fill('.search input', q); time.sleep(.05)
    time.sleep(1.5); print('fast lemur:', p.text('[data-found]')[:300])
    p.fill('.search input', 'heron'); time.sleep(.32); p.fill('.search input', 'lemur reports'); print('just after typing:', p.text('[data-found]')[:80]); time.sleep(1.5); print(p.text('[data-found]')[:200])
finally: b.close(); rig.close()
