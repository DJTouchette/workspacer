"""codex: small pages while chats are taken back, continued outside (brought up) and put in order after a kill: nothing lost, nothing taken back shown."""
from search_r2_life_lib import *
rig = Rig('r2life-pages'); ids = []
def run(name, limit, between, gone=()):
    want = {(h['session_id'], h['item'], h['snippet']) for h in find(rig, 'otter')[0]}; got, cur, n = [], None, 0
    while True:
        r = rig.http('GET', '/search?limit=%d&q=otter%s' % (limit, '&cursor=' + cur if cur else ''))[1]
        got += [(h['session_id'], h['item'], h['snippet']) for h in r['results']]; cur = r.get('next'); n += 1
        if n in between: between[n]()
        if not cur: break
    text = lambda s: {(a, c) for a, _, c in s}
    lost = text(want) - text(got); lost = {l for l in lost if l[0] not in gone or not any(w in l[1] for w in gone[l[0]])}
    print('   %-26s limit %d pages %d want %d lost %d twice %d' % (name, limit, n, len(want), len(lost), len(got) - len(set(got))), list(lost)[:3], flush=True)
    if lost: bad('%s: lost %s' % (name, list(lost)[:3]))
try:
    rig.start()
    for n in range(6): i = rig.launch('codex', 'zero%d\nSAY otter zero%d' % (n, n)); ids.append(i)
    for n, i in enumerate(ids): rig.has(i, 'otter zero%d' % n, 40); rig.settled(i)
    for n, i in enumerate(ids): turn(rig, i, 'one%d' % n, 'SAY otter one%d\n' % n)
    for limit in (1, 2, 3):
        t = ids[limit]; turn(rig, t, 'gone', 'SAY otter gone\n')
        run('reverted between pages', limit, {2: lambda: revert(rig, t, 'askgone')}, {t: ['gone']})
    for i in ids[3:]: rig.end(i, 10)
    time.sleep(1)
    for limit in (1, 2):
        f = file_of(rig, 'codex', 'otter zero3'); 
        run('continued outside', limit, {2: lambda: (outside(rig, 'codex', f, 'more\nSAY unrelated words'), time.sleep(5.2))})
    w = ids[0]; rig.say(w, 'busy\nSLOW 5\nSAY otter late answer now'); time.sleep(1)
    run('killed mid-answer', 1, {1: lambda: (rig.kill(), time.sleep(5), rig.start())})
    see(rig, 'end', ids, [('"otter zero%d"' % n, i) for n, i in enumerate(ids)])
finally: over(rig)
