"""What Workspacer writes into chats itself: a child's report, a handoff brief,
project memory and instructions.  Which of it does search give, and as whose words?"""
from rig import *
rig = Rig('search-hubtext'); S = lambda q: [(h['kind'], h['snippet'][:110], h['session_id'][:8]) for h in rig.bus('sessions.search', dict(query=q))['results']]
try:
    rig.start(); p = rig.launch('claude', 'CALL spawn_agent {"provider":"claude","message":"SAY kid-answer-emu","cwd":"%s"}\nSAY started' % rig.project); print('parent', p[:8], rig.has(p, 'kid-answer-emu', 50, None)); time.sleep(3)
    for i in rig.items(p): print('  P', i['kind'], str(i.get('text') or i.get('input') or i.get('content'))[:700].replace('\n', '⏎'))
    for q in ['fleet', 'not instructions', '"agents you started"', 'reports', 'emu']: print(q, S(q))
    try:
        h = rig.bus('launch.handoff', {'sessionId': p, 'provider': 'codex'}); print('handoff', str(h)[:200]); t = h.get('sessionId')
        if t:
            rig.settled(t, 30); time.sleep(3)
            for i in rig.items(t)[:3]: print('  T', i['kind'], str(i.get('text'))[:500].replace('\n', '⏎'))
    except Exception as e: print('handoff', str(e)[:200])
    for q in ['handoff', '"picking up"', 'brief', 'workspacer']: print(q, S(q))
finally: rig.close()
