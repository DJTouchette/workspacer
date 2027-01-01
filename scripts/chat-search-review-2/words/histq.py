"""History's own search by the first prompt, per provider: histq.py"""
from rig import *
rig = Rig('histq')
try:
    rig.start()
    for p in ('antigravity', 'codex', 'claude', 'acp'):
        s = rig.launch(p, 'walrus %s one\nSAY hi' % p); rig.has(s, 'hi'); rig.settled(s); time.sleep(1)
        print(p, 'row', {k: v for k, v in next((x for x in rig.bus('sessions.history')['sessions'] if x['sessionId'] == s), {}).items() if k in ('title', 'name', 'firstPrompt', 'mode')})
        for q in ('walrus %s one' % p, 'WALRUS %s' % p): print(p, repr(q), [(x['sessionId'] == s, x.get('title'), x.get('name'), x.get('firstPrompt')) for x in rig.bus('sessions.history', {'query': q})['sessions']])
finally: rig.close()
