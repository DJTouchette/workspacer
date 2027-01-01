#!/usr/bin/env python3
"""Linked machines of which one still runs the build from before: A reads,
messages, starts, moves and asks on B.   COV_OLD=<its binaries>
pr3_linked_mixed.py new-old|old-new|new-new   (A's build, then B's)
Then, on a new B, the same reads without the provider's files."""
import rig as rig_module
from linked_lib import *
import linked_lib

how = sys.argv[1]; BINS = {'new': rig_module.BIN, 'old': os.environ['COV_OLD']}
check = Checks('mixed-' + how)


class Build(Machine):
    def __init__(self, name):
        self.bin = BINS[how.split('-')[name.endswith('-b')]]; super().__init__(name)
    def command(self, *args): return [self.bin + '/workspacer-rust'] + super().command(*args)[1:]
    def env(self): return dict(super().env(), WORKSPACER_SHIM_BIN=self.bin + '/wks-shim')


linked_lib.Machine = Build
pair = Pair('mixed-' + how); a, b = pair.a, pair.b
ids, turns = {}, {}
def far(method, **p): return a.bus('hub:b/' + method, p)
def tool(name, **p): return a.mcp_call(name, dict(p, hub='b'))


def reads(phase):
    for p, id in ids.items():
        n = turns[id]; c = lambda what, run: check(what, run, p, phase)
        c('conversation', lambda: whole(far('sessions.conversation', sessionId=id), n))
        c('get_conversation', lambda: whole(tool('get_conversation', sessionId=id)[1], n))
        c('get_conversation lastMessage', lambda: holds(tool('get_conversation', sessionId=id, lastMessage=True)[1], 'answer-%d-kiwi' % n))
        c('get_transcript', lambda: whole(tool('get_transcript', sessionId=id)[1], n))
        c('find', lambda: holds(unasked(far('sessions.find', sessionId=id, query='answer-1-kiwi')), 'answer-1-kiwi'))
        c('search there', lambda: holds(far('sessions.search', query='answer-1-kiwi'), id))
        c('history there', lambda: holds(far('sessions.history'), id))
        def brief():
            r = far('launch.handoffBrief', sessionId=id); text = open(r['path']).read(); more = r['path'][:-3] + '-transcript.md'
            return whole(text + (open(more).read() if os.path.exists(more) else ''), n)
        c('handoff brief', brief)


def say(p, id, phase):
    n = turns[id] = turns[id] + 1; at = far('sessions.conversation', sessionId=id)['seq']
    bad, text = tool('send_message', sessionId=id, text=ask(n))
    check('message from A answered', lambda: (not bad and bool(until(lambda: whole(far('sessions.conversation', sessionId=id), n)[0], 60)), text), p, phase); b.settled(id); time.sleep(0.5)
    check('new turn behind the old place', lambda: holds(tool('get_conversation', sessionId=id, sinceSeq=at)[1], 'question-%d-mango' % n, 'answer-%d-kiwi' % n), p, phase)


def spawns(phase, word):
    parent = a.launch('claude', 'SAY ready'); a.has(parent, 'ready'); a.settled(parent); time.sleep(6)
    args = {'hub': 'b', 'cwd': b.project, 'provider': 'claude', 'message': 'task\nSLOW 3\nSAY report-' + word, 'label': 'child-' + word, 'skipPermissions': True}
    a.say(parent, 'CALL spawn_agent %s\nSAY spawned-%s' % (json.dumps(args), word)); a.has(parent, 'spawned-' + word); a.settled(parent)
    said_ = next((i for i in reversed(a.items(parent)) if i['kind'] == 'tool_result'), {}).get('content'); check.note('spawn_agent said', said_, 'claude', phase)
    def told():
        items = a.items(parent); return [i['text'] for i in items if i['kind'] == 'user_message' and 'report-' + word in i['text'] and 'CALL' not in i['text']]
    got = until(told, 40); new = 'old' not in how
    (check if new else lambda what, run, *x: check.note(what, got or 'nothing', *x))('parent is told of the end', lambda: (bool(got), got or a.chat(parent)[-3:]), 'claude', phase)


def main():
    pair.start(); pair.known()
    for p in ('claude', 'codex'):
        id = b.launch(p, ask(1)); ids[p] = id; turns[id] = 1; b.has(id, 'answer-1-kiwi'); b.settled(id)
    time.sleep(1); reads('running')
    for p, id in ids.items(): say(p, id, 'running')
    b.kill(); b.start(); pair.linked(); [b.settled(i) for i in ids.values()]; reads('B restarted')
    for p, id in ids.items(): say(p, id, 'B restarted')
    spawns('running', 'one')
    ja, jb = (rig.bus('lookout.open', {}, timeout=200)['sessionId'] for rig in (a, b)); [rig.settled(j) for rig, j in ((a, ja), (b, jb))]
    a.say(ja, 'CALL ask_peer_lookout {"hub": "b", "question": "what about answer kiwi"}\nSAY asked'); a.has(ja, 'asked', 90)
    check('ask_peer_lookout names B\'s sessions', lambda: holds(json.dumps([i for i in a.items(ja) if i['kind'] == 'tool_result']), *ids.values()), '', 'running')
    try: check.note('chat import state of B', far('sessions.chatImport'))
    except Exception as e: check.note('chat import state of B', str(e))
    for p, id in ids.items(): b.end(id)
    time.sleep(1); reads('stopped'); b.kill()
    if how.endswith('new'):
        for own in ('.claude/projects', '.codex/sessions', '.codex/archived_sessions'): shutil.rmtree(b.home + '/' + own, ignore_errors=True)
    b.start(); pair.linked(); reads('stopped, B restarted' + (', files gone' if how.endswith('new') else ''))
    a.kill(); a.start(); pair.linked(); reads('A restarted')
    if how.endswith('new'): shutil.rmtree(b.root + '/data/transcripts', ignore_errors=True); reads('copies gone too')
    # Moves: to B from A, and from B to A.
    for way, src, dst in (('to', a, b), ('from', b, a)):
        for p in ('claude', 'codex'):
            id = src.launch(p, ask(1)); src.has(id, 'answer-1-kiwi'); src.settled(id)
            def moved():
                m = a.bus('sessions.move', {'sessionId': id, way: 'b', 'brief': 'digest', 'project': dst.project, 'fullAccess': True})['moveId']
                row = lambda: next(x for x in a.bus('sessions.moves')['moves'] if x['moveId'] == m)
                until(lambda: row()['state'] in ('done', 'stopped', 'cancelled'), 90); new = row().get('newSessionId')
                if not new: return False, row()
                until(lambda: any(i['kind'] == 'assistant_text' for i in dst.items(new)), 60)
                return holds(dst.items(new)[0]['text'], 'question-1-mango', 'answer-1-kiwi')
            check('moved %s B' % way, moved, p, 'moved')


if __name__ == '__main__':
    try: main()
    finally: check.save(); pair.close()
