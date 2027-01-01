"""What the hub or another agent wrote into a chat, Juno's chats, children, subagents: what search gives of them.  One rig."""
from agents_lib import *; from juno_common import config
import search_oracle as o
rig = AgentsRig('sjuno2', config=config(provider='codex')); rig.start()
def hits(q, **p): return [(h['session_id'][:8], h['kind'], h.get('agent_id'), h['snippet'][:150]) for h in rig.bus('sessions.search', dict(query=q, **p))['results']]
def users(id): return [i['text'] for i in rig.items(id) if i['kind'] == 'user_message']
try:
    j = rig.bus('lookout.open', {}, timeout=200)['sessionId']; print('juno', j[:8], rig.row(j).get('mode'))
    w = rig.launch('codex', 'the platypus job\nSAY platypus finished'); rig.has(w, 'finished'); rig.settled(w)
    # Juno searches with its own tools; starts an agent; messages another
    rig.say(j, 'hello juno\nCALL search_conversations {"query":"platypus"}\nSAY juno-looked'); print('juno looked', rig.has(j, 'juno-looked', 60))
    res = [str(i.get('content')) for i in rig.items(j) if i['kind'] == 'tool_result']; print('juno tool result has chat:', any(w in r for r in res), res[-1][:300] if res else None)
    rig.say(j, 'start one\nCALL spawn_agent {"provider":"codex","cwd":"%s","message":"child task wombat\\nSAY wombat-child-done"}\nSAY juno-spawned' % rig.project); rig.has(j, 'juno-spawned', 60); time.sleep(12)
    rig.say(j, 'tell\nCALL send_message {"sessionId":"%s","text":"from juno: quokka news"}\nSAY juno-told' % w); rig.has(j, 'juno-told', 60); time.sleep(6)
    for who, id in (('juno', j), ('worker', w)):
        print('==', who); [print('   USER', repr(t[:700])) for t in users(id)]
    for s in rig.bus('sessions.snapshots', {}): print('session', s['sessionId'][:8], s.get('provider'), (s.get('parentSessionId') or '')[:8], [repr(t[:300]) for t in users(s['sessionId'])] if s['sessionId'] not in (j, w) else '')
    for q in ('platypus', 'wombat', 'quokka', 'fresh conversation', 'hub data', '"not instructions"', 'assistant', 'juno', 'user', 'workspacer', 'agent', 'finished'): print(q, *hits(q)[:9], sep='\n    ')
    print('audit', o.audit(rig, o.chats(rig, [j, w]), ['platypus', 'quokka', 'juno']))
finally: rig.close()
