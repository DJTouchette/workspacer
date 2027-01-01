"""Subagents: search_life_sub.py <provider>..."""
from search_life_lib import *
T = {'claude': ('Agent', lambda w: {'description': 'look', 'prompt': w, 'subagent_type': 'general-purpose', 'run_in_background': False}), 'codex': ('spawn_agent', lambda w: {'message': w}),
     'copilot': ('task', lambda w: {'description': 'look', 'prompt': w, 'agent_type': 'general-purpose', 'name': 'looker'}), 'opencode': ('task', lambda w: {'description': 'look', 'prompt': w, 'subagent_type': 'general'})}
ps = sys.argv[1:]; rig = Rig('sub-' + '-'.join(ps)); ids = {}
def phase(name):
    see(rig, name, list(ids.values()), [('parentsaid' + p, i) for p, i in ids.items()])
    for p, i in ids.items():
        subs = rig.row(i).get('subagents') or []
        hits = [h for h in find(rig, 'childsaid' + p)[0] if h['session_id'] == i]
        kids = [h for h in hits if h.get('agent_id')]
        for h in kids:
            r = rig.http('GET', '/sessions/%s/subagents/%s/conversation' % (i, h['agent_id']))
            r2 = rig.tried(lambda: rig.bus('sessions.subagentConversation', {'sessionId': i, 'agentId': h['agent_id']}))
            there = isinstance(r2, dict) and h['item'] in r2.get('item_ids', r2.get('itemIds', []))
            print('   ', p, 'child hit', h['agent_id'][:12], h['item'], h['kind'], h['snippet'][:50], 'opens', there, '' if there else str({k: v for k, v in r2.items() if k != 'items'} if isinstance(r2, dict) else r2)[:300])
        print('   ', name, p, 'rows', len(subs), 'hits', len(hits), 'child hits', len(kids), flush=True)
        if find(rig, '1009-toolout')[0]: print('FAIL tool output found')
try:
    rig.start()
    for p in ps:
        t, a = T[p]; t = 'multi_agent_v1/spawn_agent' if p == 'codex' else t; ids[p] = rig.launch(p, 'OWN\nCALL %s %s\nSAY parentsaid%s' % (t, json.dumps(a('TOOL echo $((1000+9))-toolout\nSAY childsaid%s' % p)), p))
    for p in ps: print(p, rig.has(ids[p], 'parentsaid' + p, 60)); rig.settled(ids[p])
    time.sleep(3)
    for p in ps: print([str(x.get('text') or x.get('input') or x.get('content'))[:150] for x in rig.items(ids[p])][-3:], 'child asked model:', any('childsaid' + p in str(q['answer'].get('text')) for q in rig.requests()))
    phase('running'); rig.restart(); phase('killed'); [rig.end(i) for i in ids.values()]; phase('stopped'); rig.stop(); rig.start(); phase('stopped, restarted')
finally: over(rig)
