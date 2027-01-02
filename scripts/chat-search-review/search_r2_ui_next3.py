"""/m-next: why the view slides: the top of the page before and after a turn; the same after scrolling up by hand without a search."""
from search_r2_ui_lib import *
from search_ui_next import *
from search_r2_ui_lib import base
TOP = '''const s=document.querySelector("[data-scroll]"),t=document.querySelector("[data-tx]"); const top=s.getBoundingClientRect().top; return {st:Math.round(s.scrollTop), n:t.children.length, top:[...t.children].filter(e=>e.offsetTop+e.offsetHeight>s.scrollTop).slice(0,4).map(e=>[e.className.slice(0,30)||e.tagName, e.textContent.replace(/common filler|about nothing/g,"").slice(0,40), e.offsetTop, e.offsetHeight, !!e.offsetParent])}'''
rig, ids, tx = base('r2ui-next3', n=1500, cls=WebRig); b = Browser(rig); L = ids['long']; k = 0
def turn():
    global k
    rig.say(L, 'TOOL echo work%d\nSAY newsaid%d' % (k, k)); rig.has(L, 'newsaid%d' % k, 20); rig.settled(L); k += 1; time.sleep(.7)
try:
    p = N(b, init=WATCH); rig.launch('claude', resume=L, cwd=rig.project + '/long'); time.sleep(3); rig.settled(L); rig.say(L, 'SAY resumed again'); rig.has(L, 'resumed again', 30); rig.settled(L)
    for q in ('number700x', 'number333x'):
        p.search(q); p.land(0, 20); time.sleep(1); print(q, json.dumps(p.eval(TOP))); turn(); print('  +1', json.dumps(p.eval(TOP))); turn(); print('  +2', json.dumps(p.eval(TOP)), flush=True)
    p.hash('#/'); time.sleep(.5); p.chat(L); time.sleep(1)
    p.node('await page.mouse.move(190, 400)')
    for d in (3000, 800, 700):
        for _ in range(3 if d == 3000 else 1): p.node('await page.mouse.wheel(0, -%d)' % d); time.sleep(.6)
        print('by hand', d, json.dumps(p.eval(TOP)))
        for _ in range(3): turn(); print('  +1', json.dumps(p.eval(TOP)), flush=True)
finally: b.close(); rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
