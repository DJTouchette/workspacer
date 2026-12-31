#!/usr/bin/env python3
"""Handoff of B's sessions from A (as the app does it: the brief and the next
agent on B), and what an agent on A gets when it is handed the same brief;
checkpoints, subagent chats and the assistants of both machines.
linked_handoff.py [provider ...]"""
from linked_lib import *

providers = sys.argv[1:] or PROVIDERS
pair = Pair('handoff-' + providers[0]); a, b = pair.a, pair.b
check = Checks('handoff-' + '-'.join(providers))
def far(method, **p): return a.bus('hub:b/' + method, p)


def handoffs(provider, id, phase, kinds):
    for kind, method in kinds:
        def run():
            reply = far(method, sessionId=id)
            if not reply.get('ok'): return False, reply
            path = reply['path']; b.settled(id); text = open(path).read()
            more = [w.strip('`.,') for w in text.split() if 'transcript.md' in w]
            full = text + ''.join(open(p).read() for p in more if os.path.exists(p))
            check.note('brief ' + kind, 'path %s; fallback %s; names %s' % (path, reply.get('fallback') or reply.get('note'), more), provider, phase)
            if kind == 'mechanical' and not whole(full, 2)[0]: return whole(full, 2)
            target = 'claude' if provider != 'claude' else 'codex'
            r = far('launch.spawn', provider=target, cwd=b.project, continuesFrom=id, accountFrom=id, skipPermissions=True, transport='stream',
                    message='First read the handoff brief at %s\nTOOL cat %s\nSAY took-over' % (path, path))
            new = r['sessionId']
            if not b.has(new, 'took-over'): return False, b.chat(new)
            read = json.dumps(far('sessions.conversation', sessionId=new))
            row = next(s for s in far('sessions.snapshots') if s['sessionId'] == new)
            ok = {'mechanical': 'question-1-mango', 'agent': 'agent-wrote-this', 'summary': 'question-1-mango' if reply.get('fallback') else 'model-wrote-this'}[kind] in read and row.get('continuesFrom') == id
            b.settled(new); b.end(new)
            return ok, 'continuesFrom %s; %s' % (row.get('continuesFrom'), read[:600])
        check('handoff on B, asked from A: ' + kind, run, provider, phase)


def main():
    pair.start()
    for provider in providers:
        # Each turn changes a file, for the checkpoints.
        turn = lambda n: ask(n).replace('TOOL ', 'TOOL echo %d > made-%s-%d.txt; ' % (n, provider, n))
        id = b.launch(provider, turn(1), **({'permissionMode': 'bypassPermissions'} if provider == 'antigravity' else {})); b.has(id, 'answer-1-kiwi'); b.settled(id)
        far('sessions.sendMessage', sessionId=id, text=turn(2)); until(lambda: whole(b.items(id), 2)[0]); b.settled(id)
        kinds = [('mechanical', 'launch.handoffBrief'), ('agent', 'launch.handoffAgentBrief'), ('summary', 'launch.handoffSummaryBrief')]
        handoffs(provider, id, 'running', kinds)
        def diff():
            points = far('sessions.checkpoints', sessionId=id); rows = points if isinstance(points, list) else points.get('checkpoints', points.get('turns', []))
            return bool(rows) and rows[0].get('files', 0) > 0, points
        check('checkpoints of B', diff, provider, 'running')
        b.end(id); b.kill(); b.start(); pair.linked()
        handoffs(provider, id, 'stopped+restart', [kinds[0], kinds[2]])
        check('checkpoints of B', diff, provider, 'stopped+restart')
        def gone():
            r = far('sessions.forget', sessionId=id)
            left = until(lambda: id not in [x['sessionId'] for x in far('sessions.history')['sessions']], 10)
            try: text = json.dumps(far('sessions.conversation', sessionId=id))
            except Exception as e: text = str(e)
            found = [x['session_id'] for x in far('sessions.search', query='answer-1-kiwi')['results']]
            return bool(left) and 'answer-1-kiwi' not in text and id not in found, 'left History: %s; found by search: %s; %s; the chat now: %s' % (left, id in found, json.dumps(r)[:200], text[:300])
        check('delete from A (conversation, search and history)', gone, provider, 'deleted')


if __name__ == '__main__':
    try: main()
    finally: check.save(); pair.close()
