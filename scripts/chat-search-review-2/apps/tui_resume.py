"""wks-tui: a stopped chat that only History knows, of each provider, opened from a match; a message sent at once. Same session, right provider, does the agent know the earlier words?
Run: COV_ROOTS=.. python3 tui_resume.py <tag>"""
from al import *; from web_lib import WebRig
tag = sys.argv[1]; P = ['codex', 'copilot', 'antigravity', 'acp', 'claude']; W = dict(codex='walrus', copilot='heron', claude='badger', antigravity='lemur', acp='gecko')
rig = WebRig('tui-resume-' + tag); rig.start(); ids = {}; ui = None
c = json.load(open(rig.home + '/.claude.json'))
for p in P: os.makedirs(rig.project + '/' + p); c['projects'][rig.project + '/' + p] = {'hasTrustDialogAccepted': True}
json.dump(c, open(rig.home + '/.claude.json', 'w'))
try:
    for p in P:
        ids[p] = rig.launch(p, 'remember %s\nSAY the %s speaks' % (W[p] * 2, W[p]), cwd=rig.project + '/' + p); assert rig.has(ids[p], 'the %s speaks' % W[p], 90), p
        rig.settled(ids[p]); rig.end(ids[p]); rig.bus('sessions.close', {'sessionId': ids[p]})
    rig.restart(hard=False); time.sleep(3); ui = T(rig, 150, 40); ui.start()
    for p in P:
        ui.find('"the %s speaks"' % W[p]); ui.keys('Enter', pause=.7); ui.keys('i', pause=.2); ui.type('SAY goon%s now' % p, .2); ui.save('tr-%s' % p); ui.keys('Enter', pause=.3); s0 = ui.screen(); print('   ', p, 'says on Enter:', [l.strip()[:120] for l in s0.splitlines() if 'stop' in l or 'resum' in l or 'ended' in l][:4]); ui.keys('Escape', pause=.2); ui.keys('S', pause=3)
        for _ in range(20):
            if rig.row(ids[p]).get('mode') == 'input': break
            time.sleep(.5)
        if not rig.has(ids[p], 'goon' + p, 2): ui.keys('i', pause=.2); ui.type('SAY goon%s again' % p, .2); ui.keys('Enter', pause=.5)
        ok = rig.has(ids[p], 'goon%s' % p, 30); row = rig.row(ids[p]); n = len(rig.bus('sessions.history', {'limit': 50})['sessions'])
        knew = any('goon' + p in json.dumps(r) and W[p] * 2 in json.dumps(r) for r in rig.requests())
        print('ok  ' if ok and row.get('provider') == p and n == len(P) else 'FAIL', p, 'answered in the same session', ok, 'provider', row.get('provider'), 'sessions', n, 'knew', knew, '' if ok else trim(ui.screen())[-900:], flush=True)
finally:
    if ui: ui.close()
    rig.close()
