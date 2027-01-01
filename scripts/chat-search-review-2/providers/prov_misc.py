"""What a match is called: a renamed session, an archived one, a forked one; through the engine and the hub. prov_misc.py"""
from search_life_lib import *
rig = Rig('misc')
def go(p, w, **m): i = rig.launch(p, 'plum%s\nSAY pear%s' % (w, w), **m); rig.has(i, 'pear' + w); rig.settled(i); return i
def hit(w, i): return next((h for h in rig.bus('sessions.search', {'query': w})['results'] if h['session_id'] == i), None)
def hist(i): return next((r for r in rig.bus('sessions.history', {'limit': 100})['sessions'] if (r.get('session_id') or r.get('id')) == i), {})
try:
    rig.start(); P = ('claude', 'codex', 'antigravity', 'acp', 'copilot', 'opencode', 'pi'); ids = {p: go(p, p) for p in P}
    for n, p in enumerate(P):
        i = ids[p]; r = rig.tried(lambda: rig.bus('sessions.rename', {'sessionId': i, 'title': 'Name %s' % p})); h = hit('pear' + p, i); x = hist(i)
        print('%-12s rename %s; match: %s' % (p, str(r)[:80], h and {k: h.get(k) for k in ('title', 'provider', 'cwd')}), '; history:', {k: x.get(k) for k in ('title', 'name', 'provider')}, flush=True)
        rig.bus('sessionArchive.set', {'sessionId': i, 'archived': True}); h = hit('pear' + p, i)
        if not h: fail('%s archived, running: not found' % p)
    for i in ids.values(): rig.end(i)
    rig.stop(); rig.start()
    for p, i in ids.items():
        h = hit('pear' + p, i)
        if not h or h.get('provider') != p: fail('%s archived, stopped, restarted: %s' % (p, h))
        st, r = rig.http('POST', '/sessions/%s/forget' % i) if p in ('claude', 'codex') else (0, 0)
        if st and hit('pear' + p, i): fail('%s archived and deleted: found' % p)
    print('archived: one match', {k: h[k] for k in h if k != 'cursor'})
finally: over(rig)
