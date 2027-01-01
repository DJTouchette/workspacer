"""Three machines (c: an older build with OLD=dir), the same session id on two, a subagent's match read over a link, limits of 1."""
from linked_lib import *
import linked_lib
OLD = os.environ.get('OLD')
class C(Machine):
    def command(self, *args):
        c = super().command(*args); return [OLD + '/workspacer-rust'] + c[1:] if OLD else c
pair = Pair('sthree'); a, b = pair.a, pair.b; c = C('linked-sthree-c'); check = Checks('sthree')
key = lambda hub, h: (hub, h['session_id'], h.get('agent_id'), h.get('item'), h['kind'])
def own(rig, q, hub):
    out, cur = [], None
    while True:
        r = rig.bus('sessions.search', dict(query=q, limit=100, **({'cursor': cur} if cur else {}))); out += [key(hub, h) for h in r['results']]; cur = r.get('next')
        if not cur: return out
def paged(q, limit):
    out, cur, n, states = [], None, 0, []
    while n < 200:
        r = a.bus('sessions.search', dict(query=q, limit=limit, linked=True, **({'cursor': cur} if cur else {}))); out += [key(h.get('hub', ''), h) for h in r['results']]; cur = r.get('next'); n += 1; states.append([(m['hub'], m['state']) for m in r['machines']])
        if not cur: return out, states, r['truncated']
try:
    pair.start(); c.start()
    p = c.cli('token', 'create', '--scope', 'operator', '--label', 'a', '--json'); open(a.config + '/c.token', 'w').write(json.loads(p.stdout)['token']); os.chmod(a.config + '/c.token', 0o600)
    a.bus('federation.addPeer', {'name': 'c', 'url': 'ws://127.0.0.1:%d' % c.port, 'tokenFile': 'c.token'}); pair.linked()
    for n in range(5):
        for rig in (a, b, c): s = rig.launch('antigravity', 'walrus %d\nSAY the walrus number %d' % (n, n)); rig.has(s, 'number')
    same = str(uuid.uuid4())
    for rig in (a, b, c): rig.http('POST', '/sessions/spawn-managed', dict(provider='pi', cwd=rig.project, session_id=same, first_message='walrus twin', bin=CLIS + '/pi', yolo=True, transport='stream'))
    for rig in (a, b, c): rig.has(same, 'twin'); rig.settled(same)
    time.sleep(3)
    want = own(a, 'walrus', '') + own(b, 'walrus', 'b') + own(c, 'walrus', 'c')
    for limit in (1, 4, 100):
        got, states, truncated = paged('walrus', limit)
        check('union of three, limit %d' % limit, lambda: (sorted(got, key=str) == sorted(want, key=str), 'got %d own %d of %d, by machine %s, truncated %s, states %s' % (len(got), len(set(got)), len(want), {h: sum(k[0] == h for k in got) for h in ('', 'b', 'c')}, truncated, states[0])))
        print('   twin on', sorted({k[0] for k in got if k[1] == same}), 'states', states[0], 'truncated', truncated)
    print('cli', repr(a.cli('search', '-n', '3', 'walrus').stdout[-400:]), a.cli('search', 'walrus').stderr)
    h = a.bus('sessions.history', {'linked': True}); print('history', {m: sum(s.get('hub', '') == m for s in h['sessions']) for m in ('', 'b', 'c')}, h['machines'])
    # a subagent on b
    s = b.launch('claude', 'look\nCALL Agent {"description":"d","prompt":"narwhal task\\nSAY narwhal-by-subagent","subagent_type":"general-purpose"}\nSAY parent-done'); b.has(s, 'parent-done', 40); time.sleep(3)
    r = a.bus('sessions.search', {'query': 'narwhal', 'linked': True})['results']; print([(h.get('agent_id'), h['kind'], h['snippet'][:60]) for h in r], [i['kind'] for i in b.items(s)])
    for h in [h for h in r if h.get('agent_id')][:1]:
        err, said = a.mcp_call('get_conversation', {'sessionId': h['session_id'], 'hub': 'b', 'agentId': h['agent_id'], 'beforeSeq': h['seq'] + 1, 'limit': 3}); check('subagent match read back over the link', lambda: holds(said, 'narwhal'))
    a.bus('federation.removePeer', {'name': 'b'}); print('after unlink', paged('walrus', 100)[1])
finally: check.save(); c.close(); pair.close()
