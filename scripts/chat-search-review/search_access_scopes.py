"""Who can search what: every token scope, local and linked; an agent's own MCP; the CLI; Juno; what the hub wrote."""
from linked_lib import *
import search_oracle as o
from websockets.sync.client import connect
pair = Pair('sacc'); a, b = pair.a, pair.b; check = Checks('sacc')
class As:
    """Calls with a token of its own."""
    def __init__(self, rig, token):
        self.ws = connect('ws://127.0.0.1:%d/bus' % rig.port, additional_headers={'Authorization': 'Bearer ' + token}, max_size=None, proxy=None); self.hello = json.loads(self.ws.recv(timeout=5)); self.n = 0
    def __call__(self, method, **p):
        self.n += 1; self.ws.send(json.dumps({'op': 'call', 'id': 'q%d' % self.n, 'method': method, 'params': p}))
        while True:
            f = json.loads(self.ws.recv(timeout=30))
            if f.get('id') == 'q%d' % self.n: return ('no', f['error']) if f['op'] == 'error' else ('yes', f.get('result'))
def brief(r):
    if r[0] == 'no': return 'no: ' + str(r[1])[:110]
    v = r[1]; rows = v.get('results', v.get('sessions', v.get('matches', v.get('items')))) if isinstance(v, dict) else v
    return 'yes %s %s' % (len(rows) if isinstance(rows, list) else '', [(m['hub'], m['state']) for m in (v.get('machines') or [])] if isinstance(v, dict) else '')
try:
    pair.start()
    here = a.launch('claude', 'SAY walrus at home'); there = b.launch('claude', 'SAY walrus far away')
    a.has(here, 'walrus'); b.has(there, 'walrus'); a.settled(here); b.settled(there)
    tokens = {}
    for scope in ('view', 'triage', 'operator', 'provider'):
        p = a.cli('token', 'create', '--scope', scope, '--label', scope, '--json'); tokens[scope] = json.loads(p.stdout)['token']
    tokens['owner'] = a.token
    tokens['linked b'] = open(b.config + '/peer-a.token').read().strip()
    for who, token in tokens.items():
        try: me = As(a, token)
        except Exception as e: print(who, 'cannot connect', str(e)[:80]); continue
        rows = {'search': me('sessions.search', query='walrus'), 'search linked': me('sessions.search', query='walrus', linked=True),
          'hub:b/search': me('hub:b/sessions.search', query='walrus'), 'history': me('sessions.history'), 'history linked': me('sessions.history', linked=True),
          'find': me('sessions.find', sessionId=here, query='walrus'), 'conversation': me('sessions.conversation', sessionId=here),
          'hub:b/conversation': me('hub:b/sessions.conversation', sessionId=there), 'chatImport': me('sessions.chatImport'), 'importChats': me('sessions.importChats'),
          'forged machine in cursor': me('sessions.search', query='walrus', linked=True, cursor=json.dumps({'nobody': '', 'b': ''})), 'bad linked': me('sessions.search', query='walrus', linked='yes')}
        for k, r in rows.items(): print('%-9s %-26s %s' % (who, k, brief(r)), flush=True)
    for who in ('view', 'triage', 'operator', 'provider'):
        try: print('mcp', who, a.mcp_call('search_conversations', {'query': 'walrus'}, token=tokens[who])[1][:300])
        except Exception as e: print('mcp', who, 'refused', str(e)[:100])
    # an agent itself, then a child it starts
    for p in ('claude', 'codex', 'copilot'):
        s = a.launch(p, 'hello\nCALL search_conversations {"query":"walrus"}\nSAY done-looking'); ok = a.has(s, 'done-looking', 40)
        res = [i.get('content') for i in a.items(s) if i['kind'] == 'tool_result']
        check('agent searches', lambda: (ok and any('far away' in str(r) and 'at home' in str(r) for r in res), str(res)[:500]), p)
    # the match read back through MCP
    hit = [h for h in json.loads(a.mcp_call('search_conversations', {'query': '"far away"'})[1])['results'] if h['kind'] == 'assistant'][0]
    print('hit', hit)
    said = a.mcp_call('get_conversation', {'sessionId': hit['session_id'], 'hub': hit['hub'], 'beforeSeq': hit['seq'] + 1, 'limit': 2})
    check('hit read back by seq', lambda: holds(said[1], 'walrus far away'))
    for q in (['walrus'], ['-n', '1', 'walrus'], ['the', '"far away"'], ['"far'], ['zzzz'], ['--', '-n'], ['é'], ['a\tb'], ['x' * 300], ['--json', 'walrus'], ['walrus', '--json']):
        p = a.cli('search', *q); print('cli', q if len(q[0]) < 99 else 'long', p.returncode, repr(p.stdout[:260]), repr(p.stderr[:200]))
    for q in ('x' * 300, 'a\nb', '\x00', '', 'a', 7, None): 
        try: print('bus', repr(q)[:20], len(a.bus('sessions.search', {'query': q, 'linked': True})['results']))
        except Refused as e: print('bus', repr(q)[:20], str(e)[:150])
finally:
    check.save(); pair.close()
