#!/usr/bin/env python3
"""The second session an older build makes of a terminal's own conversation:
/clear in a terminal, that build is restarted while the terminal stays open, and
the next hook is of an id it does not know.   hidden_row.py stopped|alive|cut
After the update it stays a session: listed, whole, deleted only by itself, its
words not in the terminal's chat too, which says that a part may be missing.
alive: updated while the agent runs, then a turn and a /clear; cut: kill -9 in
the middle of the terminal's delete."""
from hlib import *
mode = sys.argv[1]; rig = CRig('hiddenrow-%s-%s-%s' % (mode, OLDER, NEXT)); N = {}
try:
    use(OLDER); rig.start(); t = S(rig, 'tt', 'pty').begin(); N[t.id] = 'T'; o = S(rig, 'oo', 'stream').begin(); N[o.id] = 'OTHER'
    keys(rig, t.id, '/clear'); time.sleep(4); typed(t); time.sleep(2); rig.restart(); time.sleep(3); typed(t); time.sleep(3); name_all(rig, N); show(rig, N, 'under the older one'); print(events(rig, N))
    extra = [i for i in rows(rig) if i not in (t.id, o.id)]; say_(len(extra) == 1, 'the older build made a second session', extra); x = extra[0]
    if mode == 'alive':
        rig.kill(); use(NEXT); rig.start(); time.sleep(3); show(rig, N, 'updated, agent alive'); t.mem = [None]
        for what in ('a turn', 'cleared, a turn'):
            if what[0] == 'c': keys(rig, t.id, '/clear'); time.sleep(4)
            typed(t); time.sleep(3); show(rig, N, what)
    for s in (t, o): rig.http('POST', '/sessions/%s/signal' % s.id, {'signal': 'SIGKILL'})
    time.sleep(33); rig.stop(); use(NEXT); rig.start(); import_all(rig); time.sleep(1); name_all(rig, N); show(rig, N, 'updated'); rules(rig, [t, o], N, 'updated'); t.mem = [None]; t.resume(); t.end(); time.sleep(1); rig.restart(hard=False); import_all(rig); show(rig, N, 'resumed, stopped'); was = rules(rig, [t, o], N, 'resumed, stopped')
    if mode == 'cut':
        lock = sqlite3.connect(rig.root + '/data/chats.db', timeout=20, isolation_level=None); lock.execute('begin immediate'); r = []
        def guarded():
            try: r.append(forget(rig, t.id))
            except Exception as e: r.append(repr(e)[:80])
        th = threading.Thread(target=guarded); th.start(); print('noted', until(lambda: sql(rig, 'select * from begun_deletes'), 8, .02), 'answer', r)
        rig.kill(); lock.execute('rollback'); lock.close(); th.join(); rig.start(); import_all(rig); L = lists(rig); say_(t.id not in rows(rig) and t.id not in L['history'], 'the cut delete is finished')
        for i in (x, o.id): say_(chat_words(rig, i) == was[i] and i in L['history'], '%s is as it was' % N.get(i, 'the other one'), chat_words(rig, i))
    else: deleted_alone(rig, t.id, N, was)
    only = [w for w in was[t.id] if not any(w in was[i] for i in (x, o.id))]; f = sorted({f for f, _ in left(rig, *only)}) if only else []; say_(not f, "the deleted terminal's words are in no file of ours", f); panics(rig)
finally: done(rig)
