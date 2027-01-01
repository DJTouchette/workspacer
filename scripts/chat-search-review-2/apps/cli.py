"""`workspacer search`: says when there is more (-n 2, -n at exactly the count, default), too short, deleted, --help. Run: COV_ROOTS=.. python3 cli.py"""
from al import *
rig, ids = world('cli', {'alfa': texts('alfa', 60), 'beta': texts('beta', 60)})
try:
    def s(*a):
        r = rig.cli('search', *a); print('\n$ search', a, 'rc', r.returncode, '\n' + r.stdout[:700].rstrip(), '\n  err:', r.stderr.strip())
    s('--help'); s('common', '-n', '2'); s('opening', '-n', '2'); s('opening', '-n', '1'); s('common'); s('common', '-n', '100'); s('nosuchword'); s('otter', '-n', '100'); s('otter', '-n', '4')
    for q in ('a', '猫', '🎉', '#1', 'a a', '#', '', ' ', '"', 'é', '#12', 'ab'): s(q)
    r = rig.cli('search', 'common', '--json', '-n', '2'); print(r.returncode, r.stdout[:400], r.stderr)
    for q in ('a', 'common'): x = rig.bus('sessions.search', {'query': q, 'limit': 2}); x['results'] = len(x['results']); print(q, x)
finally: rig.close()
