#!/usr/bin/env python3
"""Is a healthy file ever left out? One of 60,000 messages is imported over and
over cut by kill -9 at random moments, and one that takes long to look over is
cut by orderly stops. Then a subagent's file that ended the engine twice: what
is told of it?   ida_count.py [seed]"""
from ida_lib import *
R = random.Random(int((sys.argv[1:] or [1])[0]))


def go_until_reading(rig, id, then):
    """Starts serve (no wait) and calls `then` once the import notes `id`."""
    try: rig.start()
    except RuntimeError as e: print('   ', str(e)[:200]); return
    threading.Thread(target=lambda: tried(lambda: rig.http('GET', '/sessions/%s/conversation?limit=5' % id, timeout=200)), daemon=True).start(); end = time.time() + 30
    while time.time() < end:
        r = rig.one('select times, far from reading where chat=?', id)
        if r and not str(r[0][0]).startswith('ERROR'): return then(r)
        if rig.one("select count(*) from imports where session_id=? and state='failed'", id) == [(1,)]: print('    left out'); return then(None)
        time.sleep(0.003)
    print('    no reading seen'); return then(None)


def main():
    rig = IdaRig('ida-count'); rig.seed()
    t = Tree('big'); tip = None
    for n in range(30000): tip = t.reply(t.user(tip))
    big = str(uuid.uuid4()); open(rig.file_of(big), 'w').write(t.lines()); rig.add(big, path=rig.file_of(big))
    slow = str(uuid.uuid4()); s = Tree('slow'); a = s.reply(s.user(None)); open(rig.file_of(slow), 'w').write(s.lines() + ''.join('{"type":"system","uuid":"%08d-0000-4000-8000-000000000000","parentUuid":"%s"}\n' % (n, a) for n in range(700000))); rig.add(slow, path=rig.file_of(slow), age=-500)
    try:
        for n in range(4):
            go_until_reading(rig, slow, lambda r: (print('   orderly stop', n, 'at', r), rig.stop()))
        print('   reading after that', rig.one('select * from reading')); rig.start(); rig.http('GET', '/sessions/%s/conversation?limit=5' % slow, timeout=300); check(len(rig.saved(slow)) == 2, 'orderly stops are not counted', (rig.saved(slow), rig.importing())); rig.stop()
        out = 0
        for n in range(9):
            def cut(r):
                wait = R.choice([0, 0.2, 0.7, 1.5, 3]); time.sleep(wait); rig.kill(); c = rig.one('select count(*) from items i join chats c on c.rowid=i.chat where c.session_id=?', big); print('   cut %d: noted %s, %.1f s later: %s items, %s' % (n, r, wait, c, rig.one('select times, far from reading'))); return rig.one('select state from imports where session_id=?', big)
            out += bool(go_until_reading(rig, big, cut))
        rig.start(); rig.http('GET', '/sessions/%s/conversation?limit=5' % big, timeout=200); s1 = rig.importing(); print('  ', s1)
        check(not [f for f in s1['failed'] if f['session_id'] == big], 'kills at random moments: the healthy file is not left out', s1)
        rig.import_all(); got = [x for _, x in rig.saved(big)]; check(got == [text_of_row(r) for r in t.rows], 'and all its 60,000 are there once, in order', (len(got), len(set(got)))); rig.stop()
        # A subagent's file.
        par = str(uuid.uuid4()); p = Tree('par'); p.reply(p.user(None)); open(rig.file_of(par), 'w').write(p.lines()); d = rig.projects() + '/%s/subagents' % par; os.makedirs(d); k = Tree('kid'); k.reply(k.user(None)); [r.update(isSidechain=True, agentId='kid1') for r in k.rows]; open(d + '/agent-kid1.jsonl', 'w').write(k.lines()); rig.stop()
        rig.add(par, path=rig.file_of(par), subagents=json.dumps([dict(id='kid1', agent_type='general-purpose', description='d', status='complete')])); c = rig.db('chats'); c.execute("insert into reading values (?, 2, 0)", (par + '\0kid1',)); c.commit(); c.close()
        rig.start(); s = rig.import_all(); print('   a subagent left out: parent', rig.saved(par), 'child', rig.saved(par, 'kid1')); told_ = [f for f in s['failed'] if f['session_id'] == par]
        # import_all asks again, which clears it: so as the background import has it.
        rig.stop(); c = rig.db('chats'); c.execute('delete from items where chat in (select rowid from chats where session_id=?)', (par,)); c.execute('delete from chats where session_id=?', (par,)); c.execute('insert or replace into reading values (?, 2, 0)', (par + '\0kid1',)); c.commit(); c.close(); rig.start(); time.sleep(14); s = rig.importing()
        print('   status', s, 'reading', rig.one('select * from reading'), 'parent', rig.saved(par), 'child', rig.saved(par, 'kid1')); check([f for f in s['failed'] if f['session_id'] == par], 'a subagent\'s chat that is left out is told of in the status', s); print('   opened:', rig.http('GET', '/sessions/%s/subagents/kid1/conversation' % par))
    finally: rig.close(); report('count')


def tried(run):
    try: return run()
    except Exception as e: return 'REFUSED %r' % e


import threading
main()
