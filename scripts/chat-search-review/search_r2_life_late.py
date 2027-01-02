"""How long what a subagent said is missing without a word, when a search ran just before; MCP paging; the CLI's limits."""
from linked_lib import *
rig = Machine('r2life-late'); rig.start()
try:
    for run in range(2):
        s = rig.launch('claude', 'look\nCALL Agent {"description":"d","prompt":"narwhal task\\nSLOW 3\\nSAY narwhal-child-%d","subagent_type":"general-purpose"}\nSAY parent-done' % run)
        rig.has(s, 'parent-done', 40); t = time.time(); seen = None; done = None; last = 'nothing before: found at once'
        while time.time() - t < 16:
            files = subprocess.run(['grep', '-rlE', '"text":"narwhal-child-%d' % run, rig.home + '/.claude/projects'], capture_output=True, text=True).stdout.split()
            if files and not done: done = time.time() - t
            r = rig.bus('sessions.search', {'query': 'narwhal-child-%d' % run})
            if any(h.get('agent_id') and h['kind'] == 'assistant' for h in r['results']): seen = time.time() - t; break
            last = r.get('incomplete'); time.sleep(.25)
        print('subagent said it at %s, found at %s, incomplete just before: %s' % (done, seen, last))
    for n in range(6): i = rig.launch('antigravity', 'zebra %d' % n); rig.has(i, 'zebra')
    got, cur = [], None
    while True:
        err, t = rig.mcp_call('search_conversations', dict(query='zebra', limit=5, **({'cursor': cur} if cur else {}))); r = json.loads(t); got += [(h['session_id'], h['item']) for h in r['results']]; cur = r.get('next')
        if not cur: break
    print('mcp paging', len(got), len(set(got)))
    for args in ({'query': 'zebra\n1'}, {'query': 'z'}, {'query': 'zebra', 'limit': 101}, {'query': 'zebra', 'linked': False}, {'query': 'zebra', 'cursor': 'x'}): print(args, rig.mcp_call('search_conversations', args)[:2].__repr__()[:220])
    for a in (['-n', '101', 'zebra'], ['-n', '0', 'zebra'], ['-n', '2', 'zebra'], ['z'], ['猫']): p = rig.cli('search', *a); print(a, p.returncode, len(p.stdout.splitlines()), repr(p.stderr))
finally: rig.close()
