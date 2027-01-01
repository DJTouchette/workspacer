#!/usr/bin/env python3
"""Two or three Claude terminals in one folder under an older build that are
cleared within the same two seconds, maybe twice, maybe with a conversation
begun by hand between them (cleared in that second too); then the update.
  same_second.py <terminals> [hand|handclear|nohand] [twice] [one|onlyhand]   `one`: only the first terminal is cleared, `onlyhand`: none of them
See hlib.rules: nobody's words in another chat or in two; what is missing is
said; every session listed, and deleted only by itself."""
from hlib import *
k = int(sys.argv[1]); opts = sys.argv[2:]; byhand = 'hand' in opts or 'handclear' in opts
rig = CRig('same-%s-%s-%s' % ('-'.join(sys.argv[1:]), OLDER, NEXT)); N = {}
def hands(): return [i for i, ws in rig.files().items() if who(ws) == ['hand']]
who = lambda ws: sorted({w.split('-')[1] for w in ws})


def all_type(ss):
    ts = [threading.Thread(target=typed, args=(s,)) for s in ss]; [t.start() for t in ts]; [t.join() for t in ts]


def clear_all(ss, h=None):
    ts = [threading.Thread(target=keys, args=(rig, s.id, '/clear')) for s in ss] + ([threading.Thread(target=h.type, args=('/clear',))] if h else [])
    [t.start() for t in ts]; [t.join() for t in ts]; time.sleep(4)


try:
    use(OLDER); rig.start(); byhand and global_hooks(rig); ss = []; h = None
    for i in range(k):
        s = S(rig, 'abc'[i] * 2, 'pty').begin(); N[s.id] = 'ABC'[i]; ss.append(s)
        if i == 0 and byhand: h = Hand(rig, '--session-id', str(uuid.uuid4())); print('by hand', h.ask(1)); time.sleep(1)
    clears = [] if 'onlyhand' in opts else ss[:1] if 'one' in opts else ss
    for n in range(2 if 'twice' in opts else 1):
        clear_all(clears, h if 'handclear' in opts else None); all_type(ss); h and print('by hand', h.ask(2 + n)); time.sleep(2)
    all_type(ss); time.sleep(2); name_all(rig, N); show(rig, N, 'under the older one'); print(events(rig, N)); h and h.quit()
    for s in ss: rig.http('POST', '/sessions/%s/signal' % s.id, {'signal': 'SIGKILL'})
    time.sleep(32); rig.stop()      # nothing is drained of a terminal that ended half a minute ago: its chat is read by an import
    use(NEXT); rig.start(); import_all(rig); time.sleep(1); show(rig, N, 'updated'); rules(rig, ss, N, 'updated'); rig.restart(hard=False); import_all(rig); import_all(rig); time.sleep(1); was = rules(rig, ss, N, 'restarted')
    gone = ss.pop(0); deleted_alone(rig, gone.id, N, was); byhand and [say_(i in lists(rig)['history'], 'by hand %s is listed' % N.get(i), '') for i in hands() if i in was]; panics(rig)
finally: done(rig)
