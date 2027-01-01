"""What Workspacer itself sends an agent as a user message: made by the real call that sends it, then searched.
hubtext.py [switch|brief|contract|juno|job ...]   Prints each user message and whether search gives it as the user's words."""
import sys; sys.path.insert(0, '/tmp/claude-0/s/685939380405/scratchpad/kit')
from handoff_rig import *
which = sys.argv[1:] or ['switch', 'brief', 'contract', 'child', 'job']
rig = Rig('hubtext'); S = lambda q, s: [(h['kind'], h['provider'], h['snippet'][:90]) for h in rig.bus('sessions.search', dict(query=q))['results'] if h['session_id'] == s]
def users(s): return [i['text'] for i in rig.items(s) if i['kind'] == 'user_message']
def judge(what, s, *queries):
    for t in users(s): print('%s: user message of %s: %r' % (what, s[:8], t[:170]))
    for q in queries: print('   search %-45r %s' % (q, S(q, s)))
try:
    rig.start()
    a = rig.launch('claude', 'the original walrus request\nSAY walrus-answer'); rig.has(a, 'walrus-answer'); rig.settled(a)
    if 'switch' in which:
        b = rig.brief(a)[0]; print('brief', {k: str(v)[:80] for k, v in b.items()})
        t = rig.launch('codex', takeover(b['path']), continuesFrom=a); rig.settled(t); time.sleep(4); judge('provider switch', t, '"taking over an in-progress session"', '"another AI coding agent"', 'handoff')
        print('   provider shown for the new chat', S('handoff', t), 'for the old', S('walrus', a), 'row', rig.row(a).get('provider'))
    if 'brief' in which:
        c = rig.launch('codex', 'zebra work\nSAY zebra-answer'); rig.has(c, 'zebra-answer'); rig.settled(c)
        r = rig.brief(c, 'launch.handoffAgentBrief')[0]; print('agent brief', str(r)[:160])
        judge('agent writes the brief', c, '"write a handoff brief"', '"take over this session"')
    if 'contract' in which or 'child' in which:
        p = rig.launch('codex', 'parent otter\nCALL spawn_agent ' + json.dumps({'provider': 'codex', 'cwd': rig.project, 'message': 'child task wombat, by the parent agent\nSAY wombat-done', 'resultSchema': {'type': 'object', 'properties': {'ok': {'type': 'boolean'}}}}) + '\nSAY parent-spawned')
        rig.has(p, 'parent-spawned', 40); time.sleep(8); judge('parent', p, 'fleet', '"worker finished"')
        for r in rig.bus('sessions.snapshots', {}):
            if r.get('parentSessionId') == p: judge('child of an agent', r['sessionId'], 'wombat', '"structured result contract"')
finally: rig.close()
