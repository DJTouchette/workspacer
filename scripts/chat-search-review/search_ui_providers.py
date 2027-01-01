"""Every agent: a match opens at its message on /m-next, live, after a kill, stopped."""
from search_ui_next import *
rig = WebRig('ui-prov'); b = None; ids = {}
P = ['claude', 'codex', 'copilot', 'pi', 'acp', 'antigravity', 'opencode']
try:
    rig.start()
    for p_ in P:
        try: ids[p_] = rig.launch(p_, 'start %s\nSAY ready%s' % (p_, p_))
        except Exception as e: print(p_, e)
    for p_, i in list(ids.items()):
        if not rig.has(i, 'ready' + p_, 90 if p_ == 'opencode' else 40): print('no answer', p_, rig.chat(i)); ids.pop(p_)
    for n in range(1, 7):
        for p_, i in ids.items(): rig.settled(i, 20); rig.say(i, 'ask %s%dq\nTOOL echo toolword\nSAY reply %s%dr' % (p_, n, p_, n))
        for p_, i in ids.items(): 
            if not rig.has(i, 'reply %s%dr' % (p_, n), 40): print('no reply', p_, n)
    time.sleep(1); b = Browser(rig); p = N(b, init=WATCH)
    def sweep(phase):
        for p_ in ids:
            for w in ('%s2q' % p_, 'reply %s2r' % p_, 'reply %s5r' % p_):
                hits = p.search(w); k = next((k for k, h in enumerate(hits) if ('Agent' in h[0]) == w.startswith('reply')), None)
                if k is None: print('FAIL no hit', phase, w, hits); continue
                got = p.land(k, 6); ok = got[0] and w in got[0][0][0] and (w.startswith('reply')) == ('ask' not in got[0][0][0])
                if not ok: print('FAIL', phase, w, hits[k][0][:80].replace('\n', '|'), got, flush=True); p.shot('prov-%s-%s' % (phase, p_))
        print(phase, 'done', list(ids), flush=True)
    sweep('live'); rig.restart(); time.sleep(3); sweep('kill')
    for i in ids.values():
        try: rig.end(i, 10)
        except Exception as e: print(e)
    time.sleep(1); p.reload(); time.sleep(1); sweep('stopped')
    print(p.said())
finally:
    if b: b.close()
    rig.close()
