#!/usr/bin/env python3
"""Deletes at odd moments: of a session whose file is being imported (many
times, at other moments), of one left out, one with only a subagent's chat, one
whose transcript another session has too, and two at once.   ida_delete2.py"""
from ida_lib import *
import threading


def tried(run):
    try: return run()
    except Exception as e: return 'REFUSED %r' % e


def main():
    rig = IdaRig('ida-delete2'); rig.seed(); ids = []
    def synth(tag, n=3, **more):
        t = Tree(tag); tip = None
        for _ in range(n): tip = t.reply(t.user(tip))
        id = str(uuid.uuid4()); open(rig.file_of(id), 'w').write(t.lines()); rig.add(id, path=rig.file_of(id), **more); return id
    big = [synth('Xbig%dX' % n, 15000, age=n) for n in range(6)]
    out = synth('XoutX'); kid = synth('XkidX'); d = rig.projects() + '/%s/subagents' % kid; os.makedirs(d); k = Tree('XchildX'); k.reply(k.user(None)); [r.update(isSidechain=True, agentId='kid1') for r in k.rows]; open(d + '/agent-kid1.jsonl', 'w').write(k.lines())
    one = synth('XsharedX'); two = str(uuid.uuid4()); t2 = Tree('XtwoX'); t2.reply(t2.user(None)); open(rig.file_of(two), 'w').write(t2.lines()); rig.add(two, path=rig.file_of(two), earlier_transcripts=json.dumps([rig.file_of(one)]))
    c = rig.db(); c.execute('update sessions set subagents=? where id=?', (json.dumps([dict(id='kid1', agent_type='x', description='d', status='complete')]), kid)); c.commit(); c.close()
    c = rig.db('chats'); c.execute('insert into reading values (?, 2, 0)', (out,)); c.commit(); c.close()
    try:
        rig.start()
        for n, id in enumerate(big):
            threading.Thread(target=lambda: tried(lambda: rig.http('GET', '/sessions/%s/conversation?limit=5' % id, timeout=200)), daemon=True).start(); time.sleep([0.02, 0.3, 0.8, 1.5, 2.5, 0.1][n]); had = rig.one('select count(*) from items i join chats c on c.rowid=i.chat where c.session_id=?', id)
            s = time.time(); print('   big %d had %s items, delete %s in %.1f s' % (n, had, tried(lambda: rig.http('POST', '/sessions/%s/forget' % id, {}, timeout=200)), time.time() - s))
        for id in big: tried(lambda: rig.http('GET', '/sessions/%s/conversation?limit=5' % id))
        time.sleep(1.5); left = [x for x in rig.left_behind('Xbig')]; check(not left and not rig.one("select session_id from chats where session_id in (%s)" % ','.join('?' * 6), *big), 'deleted while imported: nothing left', (left, rig.one('select session_id, seq from chats')))
        print('   the one left out:', rig.http('GET', '/sessions/%s/conversation' % out)[0], rig.http('POST', '/sessions/%s/forget' % out, {})); check(not rig.one('select * from reading where chat=?', out) and not rig.one('select * from imports where session_id=?', out), 'nothing noted of it is left', (rig.one('select * from reading'), rig.one('select * from imports')))
        # Only the subagent's chat is saved: the parent's file is gone by now.
        st = rig.http('GET', '/sessions/%s/subagents/kid1/conversation' % kid); c = rig.saved(kid, 'kid1'); rig.import_all(); rig.stop(); db = rig.db('chats'); db.execute("delete from items where chat in (select rowid from chats where session_id=? and agent_id='')", (kid,)); db.execute("delete from chats where session_id=? and agent_id=''", (kid,)); db.commit(); db.close(); os.remove(rig.file_of(kid)); c2 = rig.db(); [os.remove(p) for p in glob.glob(rig.root + '/data/transcripts/claude/%s*' % kid)]; rig.start()
        check('UXchildX-1' in str(rig.saved(kid, 'kid1')) and not rig.saved(kid), 'only its subagent has a chat', (rig.saved(kid, 'kid1'), rig.saved(kid))); print('   delete', rig.http('POST', '/sessions/%s/forget' % kid, {})); time.sleep(1); check(not rig.left_behind('XchildX'), 'it goes too', rig.left_behind('XchildX'))
        # Two sessions with one transcript.
        a = [str(t) for _, t in rig.chat(two)]; check(a[:2] == ['UXsharedX-1', 'AXsharedX-2'] and a[-1] == 'AXtwoX-2', 'a session with the other one\'s file before its own', a); print('   delete', rig.http('POST', '/sessions/%s/forget' % one, {})); rig.restart(); check([str(t) for _, t in rig.chat(two)] == a, 'the other keeps its copy', rig.chat(two)); check(rig.http('GET', '/sessions/%s/conversation' % one)[0] == 404, 'the deleted one is gone', rig.http('GET', '/sessions/%s/conversation' % one)); rig.import_all(); time.sleep(0.5); check([x[0] for x in rig.one('select session_id from chats')] == [two], 'after an import of all', rig.one('select session_id, seq from chats'))
        rs = []; ths = [threading.Thread(target=lambda: rs.append(rig.http('POST', '/sessions/%s/forget' % two, {}))) for _ in range(4)]; [t.start() for t in ths]; [t.join() for t in ths]; print('   four deletes at once:', rs); time.sleep(1); check(not rig.left_behind('XsharedX', 'XtwoX'), 'nothing left', rig.left_behind('XsharedX', 'XtwoX'))
    finally: rig.close(); report('delete2')


main()
