"""A conversation that never was in Workspacer (claude stand-in `--outside`, `codex exec`): not found before, all of it found once it is
resumed here, each once, with its subagent (Claude); killed; deleted: gone again, though it stays on disk. prov_adopt.py"""
from search_life_lib import *
rig = Rig('adopt'); L = {}
try:
    rig.start(); c = str(uuid.uuid4()); env = rig.env()
    run = lambda *a: subprocess.run(a, env=env, cwd=rig.project, capture_output=True, text=True, timeout=60, stdin=subprocess.DEVNULL)
    run(CLAUDE, '--session-id', c, '--outside', 'yakone\nCHILD kid1 0 yakkid\nSAY yaktwo said'); rig.outside(c, 'yakthree\nSAY yakfour said')
    run('codex', 'exec', '--dangerously-bypass-approvals-and-sandbox', 'gnuone\nSAY gnutwo said')
    f = glob.glob(rig.home + '/.codex/sessions/**/*.jsonl', recursive=True)[0]; x = re.search(r'[0-9a-f]{8}-[0-9a-f-]{27}$', f[:-6]).group(0)
    rig.http('POST', '/chats/import'); time.sleep(4); print('   before:', {w: len(find(rig, w)[0]) for w in ('yakone', 'yaktwo', 'yakkid', 'gnuone', 'gnutwo')})
    conv = rig.bus('sessions.outside', {})['conversations']; print('   outside', [(v.get('provider'), v.get('id') or v.get('sessionId')) for v in conv])
    for p, id, words in (('claude', c, ('yakone', 'yaktwo', 'yakthree', 'yakfour', 'yakkid')), ('codex', x, ('gnuone', 'gnutwo'))):
        i = rig.bus('launch.continueOutside', {'provider': p, 'id': id, 'skipPermissions': True})['sessionId']; rig.settled(i); time.sleep(1); rig.say(i, 'here%s\nSAY now%s' % (p, p)); rig.has(i, 'now' + p); rig.settled(i); must = [(w, i) for w in words + ('here' + p, 'now' + p)]
        see(rig, p + ' resumed here', [i], must); rig.kill(); rig.start(); see(rig, 'killed', [i], must); rig.end(i); print('   delete', rig.http('POST', '/sessions/%s/forget' % i)[0])
        for name, do in (('deleted', lambda: 0), ('import', lambda: (rig.http('POST', '/chats/import'), time.sleep(4))), ('restarted', lambda: (rig.stop(), rig.start(), rig.http('POST', '/chats/import'), time.sleep(3)))): do(); see(rig, name, [], [], [(w, None) for w, _ in must], n=0)
        print('   outside again:', [v.get('provider') for v in rig.bus('sessions.outside', {})['conversations']])
finally: over(rig)
