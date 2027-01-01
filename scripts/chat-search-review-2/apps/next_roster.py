"""/m-next: does a stopped session that was deleted elsewhere stay in the page's list, and for how long? Run: COV_ROOTS=.. python3 next_roster.py"""
from al import *; from search_ui_next import *
rig, ids = world('next-roster', {c: texts(c, 30) for c in ('alfa', 'beta')}, cls=WebRig, live=()); b = Browser(rig)
try:
    p = N(b, init=WATCH); p.hash('#/'); time.sleep(1); rig.bus('sessions.forget', {'sessionId': ids['alfa']}); t = time.time()
    for at in (1, 10): time.sleep(max(0, t + at - time.time())); print(at, 's:', p.text().replace(chr(10), ' | ')[:330], '| hub snapshots:', ids['alfa'] in json.dumps(rig.bus('sessions.snapshots', {})), flush=True)
    p.reload(); time.sleep(2); print('reload:', p.text().replace(chr(10), ' | ')[:400]); p.hash('#/s/' + ids['alfa']); time.sleep(3); print('its chat after the reload:', p.text().replace(chr(10), ' | ')[:300])
finally: b.close(); rig.close()
