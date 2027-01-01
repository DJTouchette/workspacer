"""When is what a subagent said found, and can it be read back (bus and MCP), with the parent running, and stopped."""
from linked_lib import *
rig = Machine('schild'); rig.start()
def found(q): r = rig.bus('sessions.search', {'query': q}); return [(h.get('agent_id'), h['kind'], h['seq'], h['item']) for h in r['results']], r.get('incomplete')
try:
  for p, call in (('claude', 'Agent {"description":"d","prompt":"narwhal task\\nSAY narwhal-by-subagent","subagent_type":"general-purpose"}'),):
    for bg in ('', ',"run_in_background":true'):
        s = rig.launch(p, 'look\nCALL ' + call[:-1] + bg + '}\nSAY parent-done'); rig.has(s, 'parent-done', 40); t = time.time()
        while time.time() - t < 25:
            hits, inc = found('narwhal-by-subagent'); mine = [h for h in hits if h[0]]
            if mine: break
            time.sleep(.5)
        print(p, 'bg' if bg else 'fg', 'found after %.1f s' % (time.time() - t), hits, inc, [str(i.get('content'))[:150] for i in rig.items(s) if i['kind'] == 'tool_result'])
        st, kids = rig.http('GET', '/sessions/%s/subagents' % s); print('  subagents', st, str(kids)[:300])
        r = rig.bus('sessions.search', {'query': 'narwhal'})['results']
        for h in [h for h in r if h.get('agent_id') and h['session_id'] == s]:
            err, said = rig.mcp_call('get_conversation', {'sessionId': s, 'agentId': h['agent_id'], 'beforeSeq': h['seq'] + 1, 'limit': 1}); print('  ', h['kind'], h['snippet'][:50], 'read back:', 'narwhal' in said, said[:120] if err else '')
            err, said = rig.mcp_call('get_conversation', {'sessionId': s, 'agentId': h['agent_id'], 'lastMessage': True}); print('   lastMessage', said[:100])
            err, said = rig.mcp_call('get_conversation', {'sessionId': s, 'agentId': h['agent_id'], 'textOnly': True, 'limit': 5}); print('   textOnly', err, said[:160])
  print('sure the parent is not given', rig.mcp_call('get_conversation', {'sessionId': s, 'agentId': 'nope'})[1][:200])
finally: rig.close()
