"""/m-next: open a deleted chat from an old result list. Phase 1: stopped while this hub ran (it is in the live list); phase 2: after a hub restart (only History knows it).
Run: COV_ROOTS=.. python3 next_deleted.py"""
import urllib.parse
from al import *; from search_ui_next import *
rig, ids = world('next-deleted', {c: texts(c, 30) for c in ('alfa', 'beta', 'gama', 'delta')}, cls=WebRig); b = Browser(rig)
def one(p, c, pause, seen=False):
    if seen: p.search('%s20q' % c); p.land(0)
    p.search('%s20q' % c); rig.bus('sessions.forget', {'sessionId': ids[c]}); time.sleep(pause); p.eval('document.querySelector("[data-hit]").click()'); time.sleep(4); print(c, 'pause', pause, 'opened before', seen, '->', p.text().replace('\n', ' | ')[:330], flush=True); p.shot('nd-' + c)
    if c == 'alfa':
        try: p.send('hello again'); time.sleep(6); print('    sent to it ->', p.text().replace('\n', ' | ')[:500]); p.shot('nd-sent'); print('    History now:', [(h.get('sessionId', h.get('id'))[:8], h.get('title')) for h in rig.bus('sessions.history', {'limit': 20}).get('sessions', [])][:8])
        except Exception as e: print('    send:', e)
try:
    p = N(b, init=WATCH); p.hash('#/'); time.sleep(1); print('home:', p.text().replace('\n', ' | ')[:300])
    print('snapshot before:', [(r.get('sessionId', '')[:8], r.get('mode')) for r in rig.bus('sessions.snapshots', {}).get('snapshots', [])] if isinstance(rig.bus('sessions.snapshots', {}), dict) else len(rig.bus('sessions.snapshots', {})))
    one(p, 'alfa', 1); one(p, 'beta', 2, True)
    for c in ('gama', 'delta'):
        try: rig.bus('sessions.close', {'sessionId': ids[c]})
        except Exception as e: print(e)
    rig.restart(hard=False); time.sleep(3); print('gama in the live list', ids['gama'] in json.dumps(rig.bus('sessions.snapshots', {}))); p.reload(); time.sleep(2)
    one(p, 'gama', 1); one(p, 'delta', 2, True)
    p.hash('#/'); time.sleep(.5)
    for q in ('a', '#', 'é', '#1', 'a a', '"', '猫', 'ab'):
        p.hash('#/history'); p.hash('#/history?q=' + urllib.parse.quote(q)); p.hash('#/'); time.sleep(.2); p.hash('#/history?q=' + urllib.parse.quote(q)); time.sleep(1.2); print('    short', repr(q), '|', p.text('[data-found]').replace('\n', ' ')[:120], '|', p.eval('return [...document.querySelectorAll(".hnote")].map(e=>e.innerText)'), flush=True)
finally: b.close(); rig.close()
