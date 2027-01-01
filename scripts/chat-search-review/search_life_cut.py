"""search_life_cut.py claude|codex [pty]: fork, fork at a message, revert, /clear, compaction; running, killed, stopped."""
from search_life_lib import *
p = sys.argv[1]; tr = {'transport': sys.argv[2]} if len(sys.argv) > 2 else {}; rig = Rig('cut-' + p + ''.join(sys.argv[2:])); ids = []
A = lambda n: 'apple' + 'abcdefghijk'[n]
P = lambda n: 'plum' + 'abcdefghijk'[n]
def turn(id, n): rig.say(id, '%s\nSAY %s answered' % (P(n), A(n))); print('   turn', n, rig.has(id, A(n), 40), flush=True) if not rig.has(id, A(n), 40) else None; rig.settled(id)
def user(id, n): return next(i for i in rig.items(id) if i['kind'] == 'user_message' and P(n) in i['text'])
def mid(id, n): u = user(id, n); return u.get('uuid') or u.get('message_id')
def phase(name, has, no=()):
    """has/no: {id: turns}"""
    see(rig, name, ids, [(w(n), i) for i, ns in has.items() for n in ns for w in (A, P)], [(w(n), i) for i, ns in dict(no).items() for n in ns for w in (A, P)])
def fork(id, at=None):
    a = {'sessionId': id}
    if at is not None: a['atMessageId'] = mid(id, at)
    r = rig.bus('launch.fork', a); ids.append(r['sessionId']); rig.settled(ids[-1]); time.sleep(1); return ids[-1]
try:
    rig.start(); id = rig.launch(p, '%s\nSAY %s answered' % (P(0), A(0)), **tr); ids.append(id); rig.has(id, A(0), 40); rig.settled(id)
    for n in (1, 2, 3): turn(id, n)
    f = g = None
    try: f = fork(id); g = fork(id, 2)
    except Exception as e: print('FORK', str(e)[:300])
    has = {id: (0, 1, 2, 3)}; no = {}
    if f: has[f] = (0, 1, 2, 3)
    if g: has[g] = (0, 1); no[g] = (2, 3)
    phase('forked', has, no)
    if f: turn(f, 4); has[f] = (0, 1, 2, 3, 4); no[id] = (4,)
    if g: turn(g, 5); has[g] = (0, 1, 5)
    phase('forks went on', has, no)
    try:
        r = rig.bus('sessions.revert', {'sessionId': id, 'userMessageId': mid(id, 2)}); print('   revert', r)
        has[id] = (0, 1); no[id] = (2, 3, 4); phase('reverted', has, no)
        turn(id, 6); has[id] = (0, 1, 6); phase('went on', has, no)
    except Exception as e: print('REVERT', str(e)[:200])
    rig.kill(); rig.start(); phase('killed', has, no)
    print('   compact', rig.tried(lambda: rig.bus('sessions.compact', {'sessionId': id}, timeout=60))); time.sleep(3); rig.settled(id)
    phase('compacted', has, no); turn(id, 7); has[id] += (7,); phase('after compaction', has, no)
    if p == 'claude':
        rig.say(id, '/clear'); time.sleep(3); rig.settled(id); turn(id, 8); has[id] += (8,); phase('/clear', has, no)
    for i in ids: rig.end(i, 10)
    phase('stopped', has, no); rig.kill(); rig.start(); phase('stopped, killed', has, no)
    rig.resume(p, id); turn(id, 9); has[id] += (9,); phase('resumed', has, no)
finally: over(rig)
