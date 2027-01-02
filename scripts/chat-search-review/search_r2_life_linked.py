"""Linked: a ticket taken off or added between pages; b off for many pages; b unlinked and linked again between pages; a chat that says the word again; revert on b while paging."""
from linked_lib import *
pair = Pair('r2life'); a, b = pair.a, pair.b
def page(cur, q, limit): return a.bus('sessions.search', dict(query=q, limit=limit, linked=True, **({'cursor': cur} if cur else {})))
def run(name, q, limit, want, between, allow=()):
    got, cur, n, st = [], None, 0, []
    while n < 80:
        r = page(cur, q, limit); n += 1; got += [(h.get('hub', ''), h['session_id'], h.get('item'), h['kind']) for h in r['results']]; st.append([m['state'] for m in r['machines']]); cur = r.get('next')
        if n in between: between[n]()
        if not cur: break
    lost = set(want) - set(got); print('  ', name, 'limit', limit, 'pages', n, 'want', len(want), 'lost', len(lost), sorted(map(str, lost))[:3], 'twice', len(got) - len(set(got)), 'states', [s for i, s in enumerate(st) if not i or s != st[i - 1]], 'last page', {k: r.get(k) for k in ('truncated', 'incomplete')}, flush=True); return lost
def want(q):
    out, cur = [], None
    while True:
        r = page(cur, q, 100); out += [(h.get('hub', ''), h['session_id'], h.get('item'), h['kind']) for h in r['results']]; cur = r.get('next')
        if not cur: return out
try:
    pair.start(); ids = {'': [], 'b': []}
    for hub, rig in (('', a), ('b', b)):
        for n in range(8): ids[hub].append(rig.launch('antigravity', 'job %d\nSAY walrus %d' % (n, n)))
        for s in ids[hub]: rig.has(s, 'walrus')
        for s in ids[hub][:6]: rig.bus('sessions.attachReference', {'sessionId': s, 'kind': 'ticket', 'key': 'WAL-7', 'title': 'walrus ticket'})
    time.sleep(3); w = want('walrus'); print('matches', len(w))
    for limit in (1, 2, 5, 9): run('quiet', 'walrus', limit, w, {})
    off = lambda: b.bus('sessions.detachReference', {'sessionId': ids['b'][0], 'kind': 'ticket', 'key': 'WAL-7'})
    print('   detach', str(b.bus('sessions.references', {'sessionId': ids['b'][0]}) if 0 else '')[:10]); 
    try: run('ticket taken off b', 'walrus', 2, w, {2: off})
    except Exception as e: print('   detach', str(e)[:200])
    one = [h for h in page(None, 'walrus', 2)['results']]; print('   first page', [(h.get('hub', ''), h['kind']) for h in one]); shown = [h for h in one if h['kind'] == 'reference'][0]; rig = b if shown.get('hub') else a; w = want('walrus')
    lost = run('a ticket already SHOWN taken off', 'walrus', 2, w, {1: lambda: rig.bus('sessions.detachReference', {'sessionId': shown['session_id'], 'kind': 'ticket', 'key': 'WAL-7'})}); print('   another ticket lost:', bool([l for l in lost if l[1] != shown['session_id']]))
    w = want('walrus'); run('b off from page 2 on', 'walrus', 3, w, {1: b.kill}); b.start(); pair.linked()
    def again(): a.bus('federation.removePeer', {'name': 'b'}); time.sleep(.5); a.bus('federation.addPeer', {'name': 'b', 'url': 'ws://127.0.0.1:%d' % b.port, 'tokenFile': 'peer-b.token', 'dispatch': True}); pair.linked()
    run('b unlinked and linked again', 'walrus', 3, w, {1: again})
    c = b.launch('codex', 'askkeep\nSAY walrus keep'); b.has(c, 'walrus keep', 40); b.settled(c); b.say(c, 'askback\nSAY walrus back'); b.has(c, 'walrus back', 40); b.settled(c); time.sleep(1)
    w = want('walrus'); u = [i for i in b.items(c) if i['kind'] == 'user_message'][-1]; lost = run('taken back on b', 'walrus', 3, w, {1: lambda: b.bus('sessions.revert', {'sessionId': c, 'userMessageId': u.get('uuid') or u.get('message_id')})}); print('   (lost of the reverted chat: %d)' % sum(l[1] == c for l in lost)); print('   now', [h['snippet'] for h in page(None, '"walrus back"', 30)['results']])
    for n in ('1', '2', '100'): p = a.cli('search', '-n', n, 'walrus'); print('   cli -n', n, len(p.stdout.splitlines()) // 2, repr(p.stderr))
finally: pair.close()
