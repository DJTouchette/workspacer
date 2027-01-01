"""What an agent's CLI writes as `user`: interruption mark, compaction summary, Codex's context.  As whose words does search give them?"""
import sys
from rig import *
BIN2 = sys.argv[1] if len(sys.argv) > 1 else None
rig = Rig('search-marks' + ('-base' if BIN2 else '')); S = lambda q: [(h['kind'], h['snippet'][:80], h['session_id'][:8]) for h in rig.bus('sessions.search', dict(query=q))['results']]
try:
    rig.start(); a, b = rig.launch('claude', 'SLOW 20\nSAY never'), rig.launch('codex', 'SAY codexhere'); rig.has(b, 'codexhere', 40)
    c = rig.launch('claude', 'SAY compact-me-please'); rig.has(c, 'compact-me-please', 40); rig.settled(c); time.sleep(2)
    d = rig.launch('codex', 'SLOW 20\nSAY never'); time.sleep(5)
    for x in (a, d): print(rig.bus('sessions.signal', {'sessionId': x, 'signal': 'SIGINT'}))
    rig.settled(a); rig.settled(d); rig.say(a, 'SAY goeson'); rig.say(d, 'SAY goeson'); rig.say(c, '/compact'); time.sleep(12)
    for name, id in (('a', a), ('c', c), ('b', b), ('d', d)): print(name, id[:8], [(i['kind'], i.get('notice'), str(i.get('text') or i.get('name') or i.get('summary'))[:110]) for i in rig.items(id)])
    for phase in ('live', 'killed'):
        for q in ['interrupted', '"session is being continued"', 'environment_context', '"AGENTS.md instructions"', 'compact-me-please', 'sandbox']: print(phase, q, S(q))
        if phase == 'live': rig.restart()
finally: rig.close()
