"""/m-next with a linked machine (new or old), on, off; paging; titles; delete.  search_ui_linked.py new|old [tag]"""
import os; import sys, rig as R, linked_lib as L
from search_ui_next import *
old = sys.argv[1] == 'old'
pair = L.Pair('r2ui-' + sys.argv[1]); a, b = pair.a, pair.b
if old:
    real = b.command; b.command = lambda *x: [R.S + '/../../163623402194/scratchpad/bin-old/workspacer-rust' if 0 else '/tmp/claude-0/s/163623402194/scratchpad/bin-old/workspacer-rust'] + real(*x)[1:]
br = None
try:
    pair.start()
    here = a.launch('codex', 'SAY the quokka is here'); live = b.launch('codex', 'SAY the quokka lives there'); ended = b.launch('codex', 'SAY the quokka ended there')
    many = [a.launch('codex', 'SAY pagingword chat%d' % n) for n in range(14)]
    far = [b.launch('codex', 'SAY pagingword farchat%d' % n) for n in range(10)]
    for r, i, w in [(a, here, 'here'), (b, live, 'lives'), (b, ended, 'ended')] + [(a, m, 'chat') for m in many] + [(b, m, 'farchat') for m in far]: assert r.has(i, w, 40)
    b.settled(ended); b.end(ended); b.bus('sessions.rename', {'sessionId': ended, 'name': 'Platypus title'}); time.sleep(2)
    if not old: o.until_indexed(b, 20)
    o.until_indexed(a, 20)
    br = Browser(a); p = N(br, init=WATCH)
    hits = p.search('quokka'); print(len(hits), [h[0].replace('\n', ' | ') for h in hits], p.text('[data-missing]'), p.text('[data-without]'))
    p.shot('linked-%s' % sys.argv[1])
    for n, h in enumerate(hits):
        p.search('quokka'); got = p.land(n, 8); print(h[0].split('\n')[0][:50], h[0].split('\n')[-1], '->', [g[0][:50] for g in got[0]] or got, got[3], flush=True)
    hits = p.search('pagingword'); seen = len(hits); print('page 1', seen, 'more button', p.eval('return !!document.querySelector("[data-more-hits]")'))
    for _ in range(4):
        if not p.eval('const e=document.querySelector("[data-more-hits]"); if(e) e.click(); return !!e'): break
        time.sleep(1.5)
    got = p.eval('return [...document.querySelectorAll("[data-hit]")].map(e=>e.innerText.split("\\n")[0])'); print('all pages', len(got), 'unique', len(set(got)), 'of 48 wanted'); print(sorted(set('chat%d' % n for n in range(14)) - set(re.findall(r'\bchat\d+', ' '.join(got)))), sorted(set('farchat%d' % n for n in range(10)) - set(re.findall(r'farchat\d+', ' '.join(got)))))
    p.search('platypus'); time.sleep(1); print('title search:', p.text('[data-list]')[:200].replace('\n', ' | '), '//', p.text('[data-found]')[:80].replace('\n', ' | '))
    b.kill(); time.sleep(3)
    hits = p.search('quokka', 12); print('off:', len(hits), repr(p.text('[data-found]')[-260:]), repr(p.text('[data-without]'))); p.shot('linked-%s-off' % sys.argv[1])
    print(p.said())
finally:
    if br: br.close()
    pair.close()
