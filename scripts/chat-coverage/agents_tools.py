#!/usr/bin/env python3
"""The hub's MCP tools that return a chat, called by real agents (Claude Code,
Codex, Copilot, OpenCode over ACP) through their own MCP connection, on a chat
of every provider: running, after an engine kill, stopped, and stopped with a
new engine.   agents_tools.py [target provider ...]"""
from agents_lib import *

targets = sys.argv[1:] or PROVIDERS
rig, table = AgentsRig('agents-tools-' + targets[0]), Table('agents_tools')


def ask(n): return 'question-%d-mango\nTOOL echo $((1000+%d))-ran\nSAY part one of %d\nSAY answer-%d-kiwi' % (n, n, n, n)


def calls(ids, seqs):
    """[(target, feature, tool, arguments, words it holds, words it lacks)]"""
    out = []
    for p in targets:
        id = {'sessionId': ids[p]}
        all = ['question-1-mango', 'question-2-mango', 'answer-1-kiwi', 'answer-2-kiwi']
        ran = ['1001-ran', '1002-ran']
        out += [(p, 'get_conversation', 'get_conversation', id, all + ran, []),
                (p, 'get_conversation lastMessage', 'get_conversation', dict(id, lastMessage=True), ['answer-2-kiwi'], ['question-', 'answer-1']),
                (p, 'get_conversation textOnly', 'get_conversation', dict(id, textOnly=True), all, ran + ['tool_use']),
                (p, 'get_conversation textOnly limit 1', 'get_conversation', dict(id, textOnly=True, limit=1), ['answer-2-kiwi', 'omittedOlder'], ['question-']),
                (p, 'get_conversation limit 2', 'get_conversation', dict(id, limit=2), ['answer-2-kiwi'], ['question-1', 'answer-1']),
                (p, 'get_conversation sinceSeq', 'get_conversation', dict(id, sinceSeq=seqs[p]), ['question-2-mango', 'answer-2-kiwi', '1002-ran'], ['question-1', 'answer-1']),
                (p, 'get_conversation sinceSeq lastMessage', 'get_conversation', dict(id, sinceSeq=seqs[p], lastMessage=True), ['answer-2-kiwi'], ['answer-1']),
                (p, 'get_transcript', 'get_transcript', id, all + ran, []),
                (p, 'get_snapshot', 'get_snapshot', id, [ids[p]], [])]
    # `lastTurn.reply` is in the row for as long as the engine has it.
    return out + [('all', 'list_agents includeEnded', 'list_agents', {'includeEnded': True}, list(ids.values()), []),
                  ('all', 'list_resumable_sessions', 'list_resumable_sessions', {'cwd': rig.project}, list(ids.values()), [])]


def phase(name, ids, seqs, readers):
    todo = calls(ids, seqs); mark = 'done-%s' % name.replace('+', '-')
    for by, r in readers.items():
        # Copilot has a list_agents of its own.
        rig.say(r, '\n'.join('CALL %s%s %s' % ('workspacer-' if by == 'copilot' else '', tool, json.dumps(args)) for _, _, tool, args, _, _ in todo) + '\nSAY ' + mark)
    for by, r in readers.items():
        if not table.check('the asking agent ends its turn', 'by ' + by, name, lambda: (rig.has(r, mark, 240), rig.chat(r)[-3:])): continue
        said = next(q for q in reversed(rig.requests()) if q['answer'].get('text') == mark and r_of(q, by))
        got = [t for role, t in said['turns'] if role == 'result'][-len(todo):]
        for (p, feature, _, _, has, not_), text in zip(todo, got):
            if by == 'codex': text = text.replace('\\"', '"')
            if by == 'copilot' and text.startswith('Output too large'): continue   # Copilot put it in a file
            table.check(feature + ' [by %s]' % by, p, name, lambda: both(holds(text, *has), lacks(text, *not_)))


def r_of(q, by):
    """Whether request `q` came from reader `by`, by how its tools are named."""
    have = q['tools']
    return {'claude': any(t.startswith('mcp__workspacer__') for t in have), 'codex': 'exec_command' in have,
            'copilot': any(t.startswith('workspacer-') for t in have), 'acp': any(t.startswith('workspacer_') for t in have)}[by]


def main():
    rig.start()
    ids, seqs = {}, {}
    for p in targets: ids[p] = rig.launch(p, ask(1))
    for p, id in ids.items():
        table.check('first answer', p, 'running', lambda: (rig.has(id, 'answer-1-kiwi'), rig.chat(id))); rig.settled(id)
        seqs[p] = rig.http('GET', '/sessions/%s/conversation' % id)[1]['seq']
        rig.say(id, ask(2))
    for p, id in ids.items(): table.check('second answer', p, 'running', lambda: (rig.has(id, 'answer-2-kiwi'), rig.chat(id))); rig.settled(id)
    readers = {p: rig.launch(p, 'SAY ready') for p in HUB_TOOLS}
    for r in readers.values(): rig.has(r, 'ready'); rig.settled(r)
    phase('running', ids, seqs, readers)
    rig.restart(); time.sleep(3)
    phase('restarted', ids, seqs, readers)
    for id in ids.values(): rig.end(id)
    time.sleep(1)
    phase('stopped', ids, seqs, readers)
    rig.restart(); time.sleep(3)
    phase('stopped+up', ids, seqs, readers)
    table.save(rig)


if __name__ == '__main__':
    try: main()
    finally: rig.close()
