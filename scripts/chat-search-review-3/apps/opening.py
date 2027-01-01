"""A task that one agent gives another (spawn_agent): nobody typed it. Who is it from in the CLI, wks-tui, wks-native and /m-next, and does a match open at it? Against it: a chat the user opened, and the user's 2nd message in the spawned one.
Run: COV_ROOTS=.. python3 opening.py <tag>"""
import urllib.parse
from agents_lib import AgentsRig, shot, tool_said
from al import *; from search_ui_next import *
rig = AgentsRig('opening-' + sys.argv[1]); b = ui = app = None
try:
    rig.start(); boss = rig.launch('codex', 'the zebra question from me\nSAY ready', manager=True); rig.has(boss, 'ready', 60); rig.settled(boss); kids = {}
    for p in ('codex', 'copilot', 'acp'):
        args = dict(provider=p, cwd=rig.project, message='the pelican task for %s\nSAY done%s' % (p, p), label='kid-' + p, skipPermissions=True, **({'acpAgent': 'oc'} if p == 'acp' else {}))
        said = tool_said(shot(rig, boss, 'CALL spawn_agent ' + json.dumps(args), 120)); m = re.search(r'"sessionId"\s*:\s*"([^"]+)"', said.replace('\\"', '"'))
        if not m: print('no spawn', p, said[:400]); continue
        kids[p] = m[1]; print(p, 'answered', rig.has(m[1], 'done' + p, 60)); rig.settled(m[1]); rig.say(m[1], 'my own pelican follow-up to %s\nSAY fine' % p); rig.has(m[1], 'fine', 30)
    def sweep(phase):
        for q in ('"pelican task"', '"pelican follow-up"', '"zebra question"'):
            rs = rig.bus('sessions.search', {'query': q, 'limit': 50})['results']; print(phase, q, sorted({(h['kind'], h['snippet'][:34], 'boss' if h['session_id'] == boss else 'kid') for h in rs}), 'opening key left' if any('opening' in h for h in rs) else '', flush=True)
    sweep('live'); rig.restart(hard=False); time.sleep(3); o.until_indexed(rig, 30); sweep('indexed, restarted')
    print(rig.cli('search', '"pelican task"').stdout[:900]); b = Browser(rig); p = N(b, init=WATCH)
    for n, h in enumerate(p.search('"pelican task"')): print('m-next', h[0].replace('\n', ' | ')); p.search('"pelican task"'); g = p.land(n, 8); print('     opens', g[0][:1], g[2])
    ui = T(rig, 150, 40); ui.start(); ui.find('"pelican task"'); print('\n'.join(l.strip() for l in ui.list.splitlines()[2:12]))
    n = ui.list.count('pelican task') - 1
    for i in range(n): ui.find('"pelican task"', i); s = ui.go(2)[0]; print('tui', i, [x for x in s if x and '──' not in x][:5])
    app = App(rig, name='opening'); app.start(); app.find('pelican task'); app.shot('opening-list'); print('native:', app.list[-900:].replace('\n', ' | ')); app.keys('Return', pause=5); print('native opens', app.text('opening-open', app.CHAT).splitlines()[:9])
finally:
    for x in (b, ui, app):
        if x: x.close()
    rig.close()
