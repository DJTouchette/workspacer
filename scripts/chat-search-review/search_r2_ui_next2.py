"""/m-next: a match far back while the agent writes: where does the view go?  search_r2_ui_next2.py <tag> [n]"""
from search_r2_ui_lib import *
from search_ui_next import *
from search_r2_ui_lib import base, texts
IN = '''const out=[]; const w=document.createTreeWalker(document.body,NodeFilter.SHOW_TEXT); let n; while(n=w.nextNode()){ const t=n.textContent; for(const m of t.matchAll(new RegExp(arg,"g"))){ const r=document.createRange(); r.setStart(n,m.index); r.setEnd(n,m.index+m[0].length); const b=r.getBoundingClientRect(); if(b.height && b.top>=40 && b.bottom<=800) out.push([m[0],Math.round(b.top)]); } } return out'''
SC = 'const s=document.querySelector("[data-scroll]"),t=document.querySelector("[data-tx]"); return [Math.round(s.scrollTop),s.scrollHeight,t.children.length,(t.textContent.match(/number\\d+x/)||[])[0]]'
N_ = int(sys.argv[2]) if len(sys.argv) > 2 else 1500
rig, ids, tx = base('r2ui-next2' + sys.argv[1], n=N_, cls=WebRig); b = Browser(rig); L = ids['long']
try:
    p = N(b, init=WATCH)
    rig.launch('claude', resume=L, cwd=rig.project + '/long'); time.sleep(3); rig.settled(L); rig.say(L, 'SAY resumed again'); print('resumed', rig.has(L, 'resumed again', 30))
    k = 0
    for q in ('number700x', 'number1000x', 'number333x', 'number150x'):
        rig.settled(L); p.search(q); g = p.land(0, 20); time.sleep(1); print(q, g[1], p.eval(IN, q), p.eval(SC))
        for turn in range(4):
            rig.say(L, 'TOOL echo work%d\nSAY newsaid%d' % (k, k)); rig.has(L, 'newsaid%d' % k, 20); rig.settled(L); k += 1; time.sleep(.7); v = p.eval(IN, r'number\d+x'); print('   after turn', [x for x in v if x[0] == q], v[:1], p.eval(SC), flush=True)
        time.sleep(6); v = p.eval(IN, r'number\d+x'); print('   idle 6 s', [x for x in v if x[0] == q], v[:1], p.eval(SC), flush=True)
finally: b.close(); rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
