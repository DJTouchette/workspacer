#!/usr/bin/env python3
"""A question to a thread, an @ mention of it (another agent's get_conversation),
its catch-up and its find and search, where no other script looks: right after a
restart, after /clear, without the provider's files, in a terminal, and of a
chat continued from outside.   pr3_ask.py claude|codex"""
import glob
from juno_common import *

provider = sys.argv[1]
rig = JunoRig('pr3-ask-' + provider, config=config(summaryProvider='claude'))
check = Checks('ask-' + provider)
OWN = {'claude': ['.claude/projects'], 'codex': ['.codex/sessions', '.codex/archived_sessions']}


def lose():
    for own in OWN[provider]: shutil.rmtree(rig.home + '/' + own, ignore_errors=True)


def turn(id, n, *more):
    rig.say(id, ask(n, 'SLOW 1', *more)); ok = rig.has(id, 'answer-%d-kiwi' % n, 60); rig.settled(id); time.sleep(0.5); return ok


def words(ns): return [w for n in ns for w in ('question-%d-mango' % n, 'answer-%d-kiwi' % n)]


def looks(phase, id, ns, gone=(), source=None):
    def asked():
        since = len(rig.requests()); word = 'asked-%d' % since
        reply = juno.ask(id, 'Why %s?' % word)
        given = [whole(r) for r in rig.requests(since) if word in whole(r)]
        lost = [w for w in words(ns) if w not in given[0]]; still = [w for w in words(gone) if w in given[0]]
        return not lost and not still and source in (None, reply['source']), 'source %s, %s; lost %s, still there %s' % (reply['source'], reply.get('transcript'), lost, still)
    check(phase, 'a question to the thread', asked)
    def mentioned():
        since = len(rig.items(reader)); mark = 'read-%d' % since
        # Claude Code keeps MCP tools aside until it searched for them.
        first = '' if provider == 'claude' else 'CALL ToolSearch {"query": "select:mcp__workspacer__get_conversation"}\n'
        rig.say(reader, first + 'CALL get_conversation %s\nSAY %s' % (json.dumps({'sessionId': id}), mark)); rig.has(reader, mark); rig.settled(reader)
        got = json.dumps([i for i in rig.items(reader)[since:] if i['kind'] == 'tool_result'])
        return not [w for w in words(ns) if w not in got], got[-400:]
    check(phase, 'an agent reads it, as an @ mention asks', mentioned)
    def caught():
        since = len(rig.requests()); r = juno.catch_up(id); p = summaries(rig, since)
        return bool(r.get('summary')) and (not p or 'answer-%d-kiwi' % ns[-1] in p[-1]), 'cached %s; %s' % (r.get('cached'), new_requests(p[-1]) if p else 'no prompt')
    check(phase, 'catch-up', caught)
    last = 'answer-%d-kiwi' % ns[-1]
    # What was typed last in the terminal is no turn of ours.
    if phase != 'outside, unsaid': check(phase, 'last message', lambda: (last in rig.mcp_call('get_conversation', {'sessionId': id, 'lastMessage': True})[1], ''))
    check(phase, 'search and find', lambda: (id in json.dumps(rig.bus('sessions.search', {'query': last})) and last in json.dumps(rig.bus('sessions.find', {'sessionId': id, 'query': last}).get('matches', rig.bus('sessions.find', {'sessionId': id, 'query': last}))), ''))


def through(name, **how):
    """One thread from its start to without its files."""
    fork = 'fork' if provider == 'claude' and not how else 'transcript'
    id = rig.launch(provider, ask(1, 'SLOW 1'), **how); rig.has(id, 'answer-1-kiwi', 90); rig.settled(id); time.sleep(1)
    check(name, 'turn 2', lambda: (turn(id, 2), rig.chat(id)[-4:]))
    looks(name + ' running', id, [1, 2], source=fork)
    def at_once():
        rig.kill(); rig.start(); since = len(rig.requests()); reply = juno.ask(id, 'Why at-once-%s?' % name)
        given = [whole(r) for r in rig.requests(since) if 'at-once-' + name in whole(r)]
        return not [w for w in words([1, 2]) if w not in given[0]], reply['source']
    check(name + ' restarted', 'a question at once', at_once)
    def at_work():
        rig.say(id, 'question-3-mango\nSLOW 8\nSAY answer-3-kiwi'); time.sleep(3); since = len(rig.requests())
        r = juno.ask(id, 'Why at-work?'); given = [whole(x) for x in rig.requests(since) if 'at-work' in whole(x)]
        return 'question-3-mango' in given[0] and r['working'], 'source %s working %s' % (r['source'], r['working'])
    check(name + ' at work', 'a question', at_work); rig.has(id, 'answer-3-kiwi'); rig.settled(id)
    top = [1, 2, 3]
    if provider == 'claude' and not how:
        before = rig.chat(id); rig.say(id, '/clear'); time.sleep(4); rig.settled(id)
        check.note(name + ' cleared', 'chat after /clear', rig.chat(id)[len(before):])
        check(name + ' cleared', 'turn 4', lambda: (turn(id, 4), rig.chat(id)[-4:])); top = [4]
        looks(name + ' cleared', id, [4])
        rig.kill(); rig.start(); rig.settled(id); time.sleep(1)
        check(name + ' cleared+up', 'the whole chat is there', lambda: ([sum('question-%d-' % n in str(t) for k, t in rig.chat(id) if k == 'user_message') for n in (1, 2, 3, 4)] == [1] * 4, rig.chat(id)))
        looks(name + ' cleared+up', id, [4])
    lose(); looks(name + ' files gone', id, top)
    rig.end(id); time.sleep(1); looks(name + ' stopped, gone', id, [1, 2, *top[-1:]])
    rig.kill(); rig.start(); time.sleep(1); rig.settled(reader) ; looks(name + ' up, gone', id, [1, 2, *top[-1:]])


def outside():
    sys.argv[1:] = [provider]; import handoff_outside as o
    o.rig = rig
    if provider == 'claude': o.terminal('claude', '--dangerously-skip-permissions', '--model', 'sonnet', ask(1), until='ran-1001', send=[(ask(2).replace('\n', ' ').replace('TOOL', '').replace('SAY', ''), 'question-2')])
    else: o.terminal('codex', '--yolo', ask(1), until='ran-1001')
    old = rig.bus('sessions.outside', {})['conversations']; old = next(c for c in old if 'question-1' in json.dumps(c))
    id = rig.bus('launch.continueOutside', {'provider': provider, 'id': old['id'], 'skipPermissions': True})['sessionId']; rig.settled(id); time.sleep(1.5)
    looks('outside, unsaid', id, [1]); check('outside', 'turn 3', lambda: (turn(id, 3), '')); looks('outside', id, [1, 3])
    rig.kill(); rig.start(); rig.settled(id); rig.settled(reader); time.sleep(1); looks('outside up', id, [1, 3])
    rig.end(id); rig.kill(); lose(); rig.start(); time.sleep(1); rig.settled(reader); looks('outside up, gone', id, [1, 3])


def main():
    global juno, reader
    rig.start(); juno = Juno(rig); rig.settled(juno.id)
    reader = rig.launch('codex' if provider == 'claude' else 'claude', 'SAY ready'); rig.has(reader, 'ready'); rig.settled(reader)
    parts = sys.argv[2:] or ['plain', 'pty', 'outside']
    if 'plain' in parts: through('plain')
    if 'pty' in parts: through('pty', transport='pty')
    if 'outside' in parts: outside()


if __name__ == '__main__':
    try: main()
    finally: check.done(rig.root + '/juno.json'); rig.close()
