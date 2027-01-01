#!/usr/bin/env python3
"""R8's fix: a subagent's chat that cannot be read is told of with its parent.
Does that hide or repeat the parent's chat, stay while it runs, and go away?
   child_note.py link|count     link: the file is a link to nowhere; count: it
ended the engine twice"""
import sys; sys.path.insert(0, '/home/user/rev/ida')
from ida_lib import *
case = sys.argv[1]


def main():
    rig = IdaRig('child-note-' + case)
    try:
        rig.start(); id = rig.launch('claude', 'SAY par-one'); rig.has(id, 'par-one'); rig.settled(id); rig.end(id); time.sleep(1); rig.stop()
        k = Tree('kid'); k.reply(k.user(None)); [r.update(isSidechain=True, agentId='kid1') for r in k.rows]; d = rig.projects() + '/%s/subagents' % id; os.makedirs(d, exist_ok=True); kid = d + '/agent-kid1.jsonl'
        if case == 'link': os.symlink('/nonexistent/kid.jsonl', kid)
        else:
            open(kid, 'w').write(k.lines()); c = rig.db('chats'); c.execute('insert into reading values (?, 2, 0)', (id + '\0kid1',)); c.commit(); c.close()
        c = rig.db(); c.execute('update sessions set subagents=? where id=?', (json.dumps([dict(id='kid1', agent_type='general-purpose', description='d', status='complete')]), id)); c.commit(); c.close()
        say = lambda what: (lambda s: (print('   %-22s saved %s failed %s' % (what, s['saved'], [f['why'][:110] for f in s['failed']])), s)[1])(rig.importing())
        words = lambda: [str(t) for k, t in rig.chat(id) if k == 'assistant_text']; child = lambda: rig.http('GET', '/sessions/%s/subagents/kid1/conversation' % id); state = lambda: rig.one('select revision, updated_at, seq from chats where session_id=? and agent_id=?', id, '')
        rig.start(); time.sleep(13); s = say('imported by itself'); check(s['failed'], 'it is told of'); check(words() == ['par-one'], 'the parent opens as ever', words()); before = state()
        rig.restart(); time.sleep(13); say('again'); check(state() == before, 'the parent is not written again', (before, state())); check(words() == ['par-one'], 'the parent opens', words())
        rig.launch('claude', 'SAY par-two', resume=id); rig.has(id, 'par-two'); rig.settled(id); say('parent runs'); check(words() == ['par-one', 'par-two'], 'resumed: its chat is whole, with no word of what is missing', words())
        rig.restart(); time.sleep(13); say('runs, engine new'); print('   the child, opened:', str(child())[:160])
        if case == 'link': os.remove(kid); open(kid, 'w').write(k.lines()); print('   -- repaired'); check(child()[0] == 200, 'the child opens now', child()); say('child opened')
        rig.end(id); time.sleep(1); words(); say('ended and opened')
        if case == 'link': rig.restart(); time.sleep(13); s = say('after the next start')
        else: rig.import_all(); s = say('asked for'); check(child()[0] == 200, 'the child opens now', child())
        check(not s['failed'] and s['saved'] == 1, 'nothing is told of any more', s); check(words() == ['par-one', 'par-two'], 'the parent at the end', words())
        print('   deleted', rig.bus('sessions.forget', {'sessionId': id})); time.sleep(1); check(not rig.one('select * from imports') and not rig.one('select * from reading') and not rig.one('select * from chats') and not say('deleted')['failed'], 'deleted: nothing left')
    finally: rig.close(); print('panics', open(rig.root + '/serve.log').read().count('panicked')); report('child note ' + case)


main()
