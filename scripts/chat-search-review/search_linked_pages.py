"""Paging a search and History over two machines: all matches once, whatever happens between pages."""
import signal as sg
from linked_lib import *
pair = Pair('spages'); a, b = pair.a, pair.b; check = Checks('spages')
key = lambda hub, h: (hub, h['session_id'], h.get('agent_id'), h.get('item'), h['kind'], h['snippet'] if h['kind'] == 'reference' else '')
def own(rig, q, hub):
    out, cur = [], None
    while True:
        r = rig.bus('sessions.search', dict(query=q, limit=100, **({'cursor': cur} if cur else {}))); out += [key(hub, h) for h in r['results']]; cur = r.get('next')
        if not cur: return out
def paged(q, limit, between=None, most=300):
    out, cur, states = [], None, []
    for n in range(most):
        r = a.bus('sessions.search', dict(query=q, limit=limit, linked=True, **({'cursor': cur} if cur else {})))
        out += [(h['rank'] if 'rank' in h else 99, key(h.get('hub', ''), h)) for h in r['results']]; states.append([m['state'] for m in r['machines']])
        if len(r['results']) > limit: print('   MORE THAN LIMIT', len(r['results']), limit)
        cur = r.get('next')
        if between: between(n)
        if not cur: return out, states
    raise RuntimeError('does not end')
def compare(name, q, limit, want, between=None):
    def run():
        got, states = paged(q, limit, between); keys = [k for _, k in got]
        missing, extra, twice = set(want) - set(keys), set(keys) - set(want), len(keys) - len(set(keys))
        return not (missing or extra or twice), 'missing %d %s extra %d twice %d of %d; states %s' % (len(missing), sorted(missing, key=str)[:3], len(extra), twice, len(want), states[:6])
    check('%s limit %d' % (name, limit), run)
try:
    pair.start(); ids = {'': [], 'b': []}
    for n in range(10):
        for hub, rig in (('', a), ('b', b)): ids[hub].append(rig.launch('antigravity', 'walrus %d\nSAY the walrus number %d of %s' % (n, n, hub or 'a')))
    for hub, rig in (('', a), ('b', b)):
        for s in ids[hub]: rig.has(s, 'number')
        for s in ids[hub][:4]:
            for m in range(4): rig.say(s, 'walrus again %d\nSAY ok walrus' % m); rig.settled(s); time.sleep(.3)
    time.sleep(3)
    want = own(a, 'walrus', '') + own(b, 'walrus', 'b'); print(len(want), 'matches')
    for limit in (1, 3, 7, 30, 100): compare('union', 'walrus', limit, want)
    for hub, rig in (('', a), ('b', b)):
        for s in ids[hub][:6]: rig.bus('sessions.attachReference', {'sessionId': s, 'kind': 'ticket', 'key': 'WAL-7', 'title': 'walrus ticket'})
    wr = own(a, 'walrus', '') + own(b, 'walrus', 'b'); print(len(wr), 'with references')
    for limit in (5, 7, 10, 30): 
        # each machine alone shows at most limit/2 references, as on one machine
        full = [k for k in wr if k[4] != 'reference']; 
        got, _ = paged('walrus', limit); refs = [k for _, k in got if k[4] == 'reference']; saids = [k for _, k in got if k[4] != 'reference']
        print('refs shown, limit', limit, len(refs), {h: sum(k[0] == h for k in refs) for h in ('', 'b')}, 'said missing', len(set(full) - set(saids)), 'twice', len(saids) - len(set(saids)))
    # said while paging
    compare('said meanwhile', 'number', 2, own(a, 'number', '') + own(b, 'number', 'b'), lambda n: n < 3 and [rig.say(ids[h][5 + n], 'hello\nSAY unrelated') for h, rig in (('', a), ('b', b))])
    want = own(a, 'number', '') + own(b, 'number', 'b')
    # slow for one page, then back
    def slow(n):
        if n == 0: os.kill(b.serve.pid, sg.SIGSTOP)
        if n == 1: os.kill(b.serve.pid, sg.SIGCONT); time.sleep(1)
    compare('slow between pages', 'number', 3, want, slow)
    os.kill(b.serve.pid, sg.SIGSTOP); t = time.time(); r = a.bus('sessions.search', {'query': 'number', 'linked': True}); print('slow first page', r['machines'], len(r['results']), round(time.time() - t, 1)); os.kill(b.serve.pid, sg.SIGCONT); time.sleep(1)
    def off(n):
        if n == 0: b.kill()
        if n == 1: b.start(); pair.linked()
    compare('killed between pages', 'number', 3, want, off)
    # History
    def hist(limit, q=None):
        out, cur, n = [], None, 0
        while True:
            r = a.bus('sessions.history', dict(limit=limit, linked=True, **({'query': q} if q else {}), **({'cursor': cur} if cur else {}))); out += [(s['updatedAt'], s.get('hub', ''), s['sessionId']) for s in r['sessions']]; cur = r.get('next'); n += 1
            if not cur or n > 99: return out
    for limit in (1, 3, 200):
        h = hist(limit); keys = [x[1:] for x in h]
        check('history limit %d' % limit, lambda: (sorted(keys) == sorted((hub, s) for hub in ids for s in ids[hub]) and [x[0] // 1000 for x in h] == sorted((x[0] // 1000 for x in h), reverse=True), '%d rows, %d own' % (len(keys), len(set(keys)))))
    check('history query', lambda: (len(hist(3, 'walrus 1')) == 2, hist(3, 'walrus 1')))
    # unlinked between pages
    def gone(n):
        if n == 0: a.bus('federation.removePeer', {'name': 'b'})
    got, states = paged('number', 3, gone); print('unlinked between pages: got', len(got), 'of', len(want), 'states', states)
    b.kill()
finally: check.save(); pair.close()
