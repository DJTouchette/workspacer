"""/m-next: repeated words, staying while the agent writes, the reader's own scrolling, streaming, back and forth, reach."""
from search_r2_ui_lib import *
from search_ui_next import *
IN = '''const out=[]; const w=document.createTreeWalker(document.body,NodeFilter.SHOW_TEXT); let n; while(n=w.nextNode()){ const t=n.textContent; for(const m of t.matchAll(new RegExp(arg,"g"))){ const r=document.createRange(); r.setStart(n,m.index); r.setEnd(n,m.index+m[0].length); const b=r.getBoundingClientRect(); if(b.height && b.top>=40 && b.bottom<=800) out.push([m[0],Math.round(b.top)]); } } return out'''
def near_next(p):
    """Whole numbers in view, and where."""
    return p.eval(IN, r'number\d+x')
rig, ids, tx = base('r2ui-next1', n=1500, cls=WebRig); b = Browser(rig); L = ids['long']; stop = False; n = 0
def writer():
    global n
    while not stop:
        try: rig2.settled(L, 20); rig2.say(L, 'TOOL echo work%d\nSAY newsaid%d %s' % (n, n, 'word ' * 60)); n += 1; rig2.has(L, 'newsaid%d' % n, 1)
        except Exception as e: print('writer', e); time.sleep(1)
        time.sleep(.3)
try:
    p = N(b, init=WATCH)
    for rep in range(0 if len(sys.argv) > 1 else 3):
        for q in ('otter', 'beaver', 'lynx paw'):
            w = backs(rig, L, tx, q)
            for nth, back in enumerate(w):
                hits = p.search(q); got = p.land(nth, 20); f = got[0]; time.sleep(.5); nums = [x[0] for x in near_next(p)]
                fy = p.eval('const e=document.querySelector(".found"); if(!e) return null; const b=e.getBoundingClientRect(); return [e.textContent.slice(0,60), Math.round(b.top)]')
                print(rep, q, nth, 'back', back, 'found', f and f[0], 'now', fy, 'nums', nums[:3], nums[-3:], got[2][:2], flush=True)
    for q in ('puffin',): p.search(q); print(q, p.land(0, 25)[:3], p.eval(IN, 'puffin'), flush=True); p.shot('next1-puffin')
    rig.launch('claude', resume=L, cwd=rig.project + '/long'); time.sleep(3); rig.settled(L); rig.say(L, 'SAY resumed again'); print('resumed', rig.has(L, 'resumed again', 30))
    import copy; rig2 = copy.copy(rig); rig2.ws = None; rig2.connect(); th = threading.Thread(target=writer, daemon=True); th.start(); time.sleep(2)
    for q in ('number700x', 'number45x', 'number1000x'):
        p.search(q); w0 = n; g = p.land(0, 20); ys = []
        for _ in range(8): ys.append([y for _, y in p.eval(IN, q)][:1]); time.sleep(1)
        print('live', q, g[1], ys, 'turns', n - w0, flush=True)
    # the reader scrolls by hand
    p.node('await page.mouse.move(190, 400); await page.mouse.wheel(0, 1500)'); time.sleep(.5); a = near_next(p); time.sleep(4); c = near_next(p); print('wheel', a[:2], c[:2])
    p.shot('next1-scrolled'); print('buttons', p.eval('return [...document.querySelectorAll("button")].filter(b=>b.offsetParent).map(b=>(b.getAttribute("aria-label")||b.innerText).slice(0,30))'))
    p.search('heron speaks'); p.land(0, 8); p.search('number700x'); p.land(0, 20); print('back again', p.eval(IN, 'number700x'))
    stop = True; th.join(30); rig.settled(L); rig.say(L, 'SLOW 16\nSAY ' + 'alpha ' * 30 + 'quetzal ' + 'omega ' * 90 + 'thelast'); time.sleep(5)
    for k in range(3): h = p.search('quetzal'); print('stream', len(h), [x[0][-30:] for x in h[:2]], p.land(0, 4)[:3], p.eval(IN, 'quetzal'), flush=True)
    time.sleep(12); print('after', p.eval(IN, 'quetzal'), p.eval(IN, 'thelast'))
    for back in (1450, 1499): p.search('number%dx' % back); g = p.land(0, 30); print('reach', back, g[:3], p.eval(IN, 'number%dx' % back), flush=True)
    print(p.said())
finally: stop = True; b.close(); rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
