"""wks-native: a stopped chat of each provider, opened from a match, then a message is sent: same session, right provider, and does the agent know what was said before? Also in a fresh hub (the chat is in no list).
Run: COV_ROOTS=.. python3 native_resume.py <tag> [provider ...]"""
from al import *
tag = sys.argv[1]; P = sys.argv[2:] or ['codex', 'copilot', 'claude', 'antigravity', 'acp']
from web_lib import WebRig
rig = WebRig('native-resume-' + tag); rig.start(); ids = {}; app = App(rig, name='res' + tag)
c = json.load(open(rig.home + '/.claude.json'))
for p in P: os.makedirs(rig.project + '/' + p); c['projects'][rig.project + '/' + p] = {'hasTrustDialogAccepted': True}
json.dump(c, open(rig.home + '/.claude.json', 'w'))
W = dict(codex='walrus', copilot='heron', claude='badger', antigravity='lemur', acp='gecko', pi='ibex', opencode='otter')
def sent(p, n): 
    """What reached the model with this message."""
    for r in reversed(rig.requests()):
        t = json.dumps(r)
        if 'goon%s%d' % (p, n) in t: return t
    return ''
try:
    for p in P:
        ids[p] = rig.launch(p, 'remember %s\nSAY the %s speaks' % (W[p] * 2, W[p]), cwd=rig.project + '/' + p); assert rig.has(ids[p], 'the %s speaks' % W[p], 90), (p, rig.chat(ids[p]))
        rig.settled(ids[p]); print(p, 'ended', rig.end(ids[p]))
    for turn, how in ((1, 'stopped, hub goes on'), (2, 'after a hub restart')):
        if turn == 1: app.start()
        else:
            app.quit()
            for i in ids.values():
                for what in (lambda: rig.end(i), lambda: rig.bus('sessions.close', {'sessionId': i})):
                    try: what()
                    except Exception as e: print('    ', e)
            time.sleep(1); rig.restart(hard=False); time.sleep(3); app.launch()
        for p in P:
            inlist = ids[p] in json.dumps(rig.bus('sessions.snapshots', {}))
            app.find('the %s speaks' % W[p], wait=2); app.keys('Return', pause=3); s1 = app.text('nr-%s-%s-%d' % (tag, p, turn), app.CHAT)
            app.keys('Escape', pause=.4)   # the find bar
            app.click(640, 854)
            app.type('SAY goon%s%d now' % (p, turn), .5); app.keys('ctrl+Return', pause=1); ok = rig.has(ids[p], 'goon%s%d' % (p, turn), 30); time.sleep(1)
            row = rig.row(ids[p]); app.shot('nr-%s-%s-%d-sent' % (tag, p, turn)); others = [h.get('sessionId', h.get('id')) for h in rig.bus('sessions.history', {'limit': 50}).get('sessions', [])]
            print('ok  ' if ok and row.get('provider') == p and len(others) == len(P) else 'FAIL', how, p, 'in the live list before:', inlist, '| match shown:', W[p] in s1, '| answered in the same session:', ok, '| provider', row.get('provider'), '| sessions', len(others), '| knew earlier words:', (W[p] * 2) in sent(p, turn), flush=True)
            if not ok: print('    chat', rig.chat(ids[p])[-4:], '| row mode', row.get('mode'), row.get('provider'), '| screen', app.text(None, app.CHAT).replace('\n', ' | ')[-500:])
finally: app.close(); rig.close()
