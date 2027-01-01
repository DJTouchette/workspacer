#!/usr/bin/env python3
"""A row an older build really makes of a terminal's own conversation: /clear in
a terminal, that build is restarted while the terminal stays open, and the next
hook is of an id it does not know. hidden_row.py stopped|alive|cut|cutpart
stopped: hidden, whole in its owner's chat, and gone with it, in every file;
alive: updated while the agent runs; cut: kill -9 while the delete waits for chats.db."""
from hlib import *
mode = sys.argv[1]; rig = CRig('hiddenrow-%s-%s-%s' % (mode, OLDER, NEXT)); N = {}
def tables(*ids):
    """Every row in either database that names one of the ids."""
    out = {}
    for db in ('state', 'chats'):
        for t in [r['name'] for r in sql(rig, "select name from sqlite_master where type='table'", db=db)]:
            for c in [r['name'] for r in sql(rig, 'pragma table_info("%s")' % t, db=db)]:
                if c not in ('id', 'session_id'): continue
                for id in ids:
                    n = sql(rig, 'select count(*) n from "%s" where "%s"=?' % (t, c), id, db=db)[0]['n']
                    if n: out['%s.%s %s' % (db, t, N.get(id))] = n
    return out
def same(when): got = chat_words(rig, t.id); return say_(got == t.chat, '%s: the chat is whole' % when, got)
try:
    use(OLDER); rig.start(); t = S(rig, 'tt', 'pty').begin(); N[t.id] = 'T'; o = S(rig, 'oo', 'pty', cwd=rig.home).begin(); N[o.id] = 'OTHER'
    keys(rig, t.id, '/clear'); time.sleep(4); typed(t); time.sleep(2); rig.restart(); time.sleep(3); typed(t); time.sleep(3); name_all(rig, N); show(rig, N, 'under the older one'); print(events(rig, N))
    extra = [i for i, r in rows(rig).items() if i not in (t.id, o.id)]; say_(len(extra) == 1, 'the older build made a second session', extra); x = extra[0]
    if mode == 'alive':
        rig.kill(); use(NEXT); rig.start(); time.sleep(3); show(rig, N, 'updated, agent alive'); L = lists(rig); say_(x not in L['live'] + L['history'], 'the second one is listed no more', L); say_(rig.row(t.id).get('mode') == 'input', 'T is at its prompt', rig.row(t.id).get('mode'))
        t.turn(check=False); same('a message on'); t.clear(); t.mem = [None]; t.turn(check=False); same('cleared'); say_(x not in lists(rig)['live'], 'still one'); print('to the hidden one:', end=' ')
        try: print(rig.say(x, 'ask-zz-01x\nSAY said-zz-01x')); 
        except Refused as e: print('refused', e)
        time.sleep(3); print('the hidden row', rig.row(x).get('mode'), 'T', t.words()[-4:], 'delete of T while it runs', forget(rig, t.id)[0]); t.end()
    else:
        for s in (t, o): rig.http('POST', '/sessions/%s/signal' % s.id, {'signal': 'SIGKILL'})
        time.sleep(2); rig.stop(); use(NEXT); rig.start(); import_all(rig); show(rig, N, 'updated'); L = lists(rig); say_(x not in L['live'] + L['history'], 'the second one is listed no more', L)
    same('updated'); t.mem = [None]; t.resume(); same('resumed'); t.end(); time.sleep(1); same('stopped'); print('notices', notices(rig, t.id)); rig.restart(hard=False); import_all(rig); same('restarted'); print('before the delete', tables(t.id, x))
    if mode.startswith('cut'):
        lock = sqlite3.connect(rig.root + '/data/chats.db', timeout=20, isolation_level=None); lock.execute('begin immediate')
        r = []
        def guarded():
            try: r.append(forget(rig, t.id))
            except Exception as e: r.append(repr(e)[:80])
        th = threading.Thread(target=guarded); th.start(); noted = until(lambda: sql(rig, 'select * from begun_deletes'), 8, .02); print('noted', noted, 'answer', r)
        rig.kill(); lock.execute('rollback'); lock.close(); th.join(); rig.start(); time.sleep(1)
    else: print('delete', forget(rig, t.id)); show(rig, N, 'deleted')
    for when in ('at once', 'after a start', 'after another'):
        L = lists(rig); say_(t.id not in L['live'] + L['history'], 'deleted, %s: T is listed no more' % when); say_(x not in L['live'] + L['history'], 'deleted, %s: the hidden one did not come back' % when, chat_words(rig, x))
        left_ = left(rig, *[w for w in t.chat]) if when != 'at once' else []; say_(not tables(t.id, x) or when == 'at once', 'deleted, %s: no row names them' % when, tables(t.id, x)); say_(not left_, 'deleted, %s: no words left' % when, sorted({f for f, _ in left_}))
        rig.restart(hard=False); import_all(rig); time.sleep(1)
    say_(chat_words(rig, o.id)[:2] == o.chat and o.id in lists(rig)['history'], 'the other session is whole'); print('from outside', [N.get(c.get('id')) for c in rig.bus('sessions.outside', {})['conversations']]); panics(rig)
finally: done(rig)
