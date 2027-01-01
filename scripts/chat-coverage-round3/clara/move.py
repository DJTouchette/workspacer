#!/usr/bin/env python3
"""/clear, then the session moves to another Claude account (a second config
folder), goes on there, clears there, moves back. Costs too.   move.py stream|pty"""
from clib import *
t = sys.argv[1]; rig = CRig('clara-move-%s-%s' % (t, BUILD)); other = rig.home + '/.claude-two'
os.makedirs(other); shutil.copy(rig.home + '/.claude/settings.json', other); shutil.copy(rig.home + '/.claude.json', other + '/.claude.json')


def usd(s, want, when):
    """`want`: what its turns cost, by the tokens of its requests (100 + n in, 20 out each)."""
    until(lambda: abs((s.cost()['usd'] or 0) - want) < 1e-6, 5); u = s.cost(); say_(abs(u['usd'] - want) < 1e-6, '%s: cost %s' % (s.name, when), 'is %s, should be %.6f' % (u, want)); return u['usd']


def spent(s):
    """What the files say was spent: each answer of this session once."""
    n = [r['n'] for r in rig.requests() if r['answer'].get('text', '') in s.chat]
    return sum((100 + x) * 4e-6 + 20 * 2e-5 for x in n)


def move(s, p):
    f = s.file(); r = rig.bus('sessions.endAndResume', {'sessionId': s.id, 'profileId': p}); rig.settled(s.id, 30); time.sleep(1.5); print('     moved', r, 'config_root', rig.row(s.id).get('config_root'), rig.rowdb(s.id), flush=True)


try:
    rig.start(); add = lambda n, d: [p for p in (rig.bus('profiles.add', {'name': n, 'configDir': d}), rig.bus('profiles.list', {}))][1]
    add('two', other); ps = add('one', rig.home + '/.claude'); pid = {p['name']: p['id'] for p in ps}; print(pid)
    s = S(rig, 'aa', t).begin(); s.turn(); s.fail(); s.clear(); s.turn(); s.turn(); s.right('before'); print('usd', s.cost(), spent(s)); base = usd(s, spent(s), 'before')
    move(s, pid['two']); s.right('moved'); usd(s, spent(s), 'moved'); s.turn(); s.right('a turn there'); usd(s, spent(s), 'a turn there'); rig.restart(); time.sleep(2); s.right('killed, up'); usd(s, spent(s), 'up')
    s.clear(); s.turn(); s.right('cleared there'); usd(s, spent(s), 'cleared there'); s.end(); s.resume(); s.right('resumed there'); print(rig.rowdb(s.id))
    move(s, pid['one']); s.turn(); s.right('back'); usd(s, spent(s), 'back'); s.end(); rig.restart(); s.right('and up'); s.resume(); s.right('and resumed'); usd(s, spent(s), 'at the end')
    a = S(rig, 'bb', t).begin(); a.turn(); a.clear(); usd(a, spent(a), 'cleared'); move(a, pid['two']); a.right('moved right after the /clear'); usd(a, spent(a), 'moved right after the /clear'); a.turn(); a.right('a turn'); usd(a, spent(a), 'a turn'); a.end(); rig.restart(); a.right('up'); usd(a, spent(a), 'up'); print(rig.rowdb(a.id), rig.files(), rig.files(other))
    rig.stop(); rig.drop_chats(); rig.start(); time.sleep(1); s.right('imported'); a.right('imported')
finally: done(rig)
