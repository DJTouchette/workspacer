"""wks-tui: a chat deleted meanwhile, opened from an old result list: never read; read before; open in a tab right now; in the live list after a hub restart. Run: COV_ROOTS=.. python3 tui_deleted.py"""
from al import *
names = ('alfa', 'beta', 'gama', 'delta')
rig, ids = world('tui-deleted', {c: texts(c, 600) for c in names}); t = None
def one(c, read, stay):
    if read: t.find('%s100q' % c); t.go(1.5)
    t.find('%s500q' % c, esc=not stay); print('\n==', c, 'read before', read, 'chat left open', stay, 'listed', '%s500q' % c in '\n'.join(t.list.splitlines()[4:10]))
    rig.bus('sessions.forget', {'sessionId': ids[c]}); time.sleep(.5); t.keys('Enter', pause=0); at = time.time()
    for a in (.3, 1, 2, 4): time.sleep(max(0, at + a - time.time())); s = t.screen(); print('  %.1f told=%s text=%s' % (a, 'was deleted' in s, sorted(set(re.findall(r'%s\d+q' % c, s)))[:4]), flush=True)
    print(trim(s)[:1500])
try:
    t = T(rig, 150, 30); t.start(); one('alfa', False, False); one('beta', True, False); one('gama', True, True)
    t.close(); rig.restart(hard=False); time.sleep(2); t = T(rig, 150, 30, name='t2'); t.start(); one('delta', True, False)
finally:
    if t: t.close()
    rig.close()
