#!/usr/bin/env python3
"""Juno's own chat, with Juno on one provider: her tools reading another
thread, the running recap, reactions both ways, the engine killed, her session
stopped, and a fresh start.   juno_self.py claude|codex|copilot|antigravity"""
from juno_common import *

provider = sys.argv[1]
tools = provider != 'antigravity'  # the stand-in cannot call MCP tools
rig = JunoRig('juno-self-' + provider, config=config(**({} if tools else {'summaryProvider': 'claude'})))
check = Checks(provider)
turns = 0


def say(*lines, reply=None):
    """The user's next message to Juno. Returns what reached the model with it."""
    global turns
    turns += 1; n = turns; since = len(rig.requests())
    rig.say(juno.id, '\n'.join(['question-%d-mango' % n, *lines, 'SAY ' + (reply or 'answer-%d-kiwi' % n)]))
    said = until(lambda: any('question-%d-mango' % n in str(t) for k, t in rig.chat(juno.id) if k == 'user_message') and rig.chat(juno.id)[-1][0] == 'assistant_text' and rig.row(juno.id).get('mode') in ('input', 'idle'), 90)
    time.sleep(0.7)
    return said, [whole(r) for r in rig.requests(since)]


def tool(phase, name, args, want):
    """Juno calls one of her tools; its result must hold `want`."""
    def run():
        # Claude Code keeps most MCP tools aside until it searched for them.
        first = ['CALL ToolSearch ' + json.dumps({'query': 'select:mcp__workspacer__' + name})] if provider == 'claude' and name in ('ask_fork', 'catch_up_lineage') else []
        ok, _ = say(*first, 'CALL %s %s' % (name, json.dumps(args)))
        items = rig.items(juno.id); at = max(i for i, x in enumerate(items) if x['kind'] == 'user_message')
        got = json.dumps([x for x in items[at:] if x['kind'] in ('tool_use', 'tool_result')], ensure_ascii=False)
        missing = [w for w in want if w not in got]
        return ok and not missing, 'without %s: %s' % (missing, got[:700]) if missing else got[-300:]
    check(phase, 'Juno calls ' + name, run)


def message(text, kind='assistant_text', which=0):
    return [i for i in rig.items(juno.id) if i['kind'] == kind and text in i.get('text', '')][which]


def reactions():
    """[(by, emoji, text of the message it is on, its place among the messages)]"""
    reply = rig.bus('sessions.conversation', {'sessionId': juno.id}); items = [i for i in reply['items'] if i['kind'] in ('user_message', 'assistant_text')]
    out = []
    for r in (reply.get('reactions') or {}).get('items', []):
        at = next((n for n, i in enumerate(items) if i.get('message_id') == r['message_id']), None)
        out.append((r['by'], r['emoji'], None if at is None else items[at]['text'][-14:], at))
    return sorted(out, key=str)


def kept(phase, was, chat):
    check(phase, 'reactions are on the same messages', lambda: (reactions() == was, '%s; were %s' % (reactions(), was) if reactions() != was else len(was)))
    def same():
        now = [c for c in rig.chat(juno.id) if c[0] in ('user_message', 'assistant_text')]
        return now == chat, '%d messages, were %d%s' % (len(now), len(chat), '' if now == chat else ': %s' % now[-3:])
    check(phase, 'her chat is the same', same)


def recapped(phase, numbers):
    def run():
        got = until(lambda: [whole(r) for r in rig.requests() if 'Keep a running recap' in whole(r) and 'about to be reset' not in whole(r)][recaps:], 40)
        if not got: return False, 'no recap was written'
        since = got[-1].split('The conversation since, oldest first:')[-1]
        q, a = ([int(n) for n in re.findall(p, since)] for p in (r'question-(\d+)-mango', r'User: <<<question-(\d+)-mango.*?>>>\nAssistant: <<<', ))
        a = [int(n) for n in re.findall(r'User: <<<question-(\d+)-mango(?:(?!User: <<<).)*?Assistant: <<<', since, re.S)]
        return q == numbers and a == numbers, 'questions %s with replies %s; want %s; briefing %s' % (q, a, numbers, juno.briefing()['memory'].get('recap'))
    global recaps
    check(phase, 'the running recap', run); recaps += 1


def chat(): return [c for c in rig.chat(juno.id) if c[0] in ('user_message', 'assistant_text')]


recaps = 0


def main():
    global juno
    rig.start()
    thread = rig.launch('codex', 'thread-words\nTOOL echo thread-tool\nSAY thread-answer'); rig.has(thread, 'thread-answer'); rig.settled(thread)
    juno = Juno(rig, provider=provider); rig.settled(juno.id)
    check('running', 'opens on ' + provider, lambda: (rig.row(juno.id).get('provider') == provider, rig.row(juno.id).get('provider')))
    p = 'running'
    if tools:
        time.sleep(8)  # her CLI connects to the MCP server while she already answers
        tool(p, 'ask_fork', {'sessionId': thread, 'question': 'probe-question'}, ['reader-answer'])
        check(p, 'the reader was given the thread', lambda: (any('probe-question' in whole(r) and 'thread-words' in whole(r) and 'thread-answer' in whole(r) for r in rig.requests()), ''))
        tool(p, 'catch_up_lineage', {'rootId': thread}, ['lineage-summary'])
        tool(p, 'lookout_briefing', {}, [thread, 'finished', 'lineage-summary'])
        tool(p, 'get_conversation', {'sessionId': thread}, ['thread-answer'])
        tool(p, 'react', {}, ['question-5-mango'])
    else:
        for _ in range(5): say()
    recapped(p, [1, 2, 3, 4, 5])
    say(reply='Done.'); say(reply='Done.'); say(reply='Done.')
    def user_reacts(which, emoji='👍'): return rig.bus('sessions.react', {'sessionId': juno.id, 'messageId': message('Done.', which=which)['message_id'], 'emoji': emoji})
    # The middle one of three equal replies: only its id tells it from the others.
    check(p, "the user's reaction on her message", lambda: (user_reacts(1)['ok'], reactions()))
    was, had = reactions(), chat(); time.sleep(2)
    where = lambda: (rig.http('GET', '/sessions/%s/conversation' % juno.id)[1]['seq'], json.load(open(rig.root + '/data/lookout-memory.json'))['cursor'])
    check.note(p, 'last seq, and where the recap read to', where())
    rig.kill(); rig.start(); rig.settled(juno.id); time.sleep(1); p = 'restarted'
    check.note(p, 'last seq, and where the recap read to', where())
    kept(p, was, had)
    check(p, 'lookout.open keeps the session', lambda: (lambda o: (o['sessionId'] == juno.id and not o['started'], o))(rig.bus('lookout.open', {}, timeout=200)))
    def told():
        ok, sent = say(); mine = '\n'.join(sent) if tools else message('question-%d-mango' % turns, 'user_message')['text'] + 'answer-1-kiwi'  # the stand-in asks no model
        return ok and 'lookout-reactions' in mine and 'reacted' in mine and 'answer-1-kiwi' in mine, 'reactions told: %s; knows her earlier chat: %s' % ('lookout-reactions' in mine, 'answer-1-kiwi' in mine)
    check(p, 'goes on, told of the reaction', told)
    check(p, 'a reaction on a message from before', lambda: (user_reacts(0, '❤️')['ok'], reactions()))
    if tools: tool(p, 'react', {}, ['question-%d-mango' % (turns + 1)])
    else: say()
    recapped(p, [6, 7, 8, 9, 10])
    was, had = reactions(), chat(); p = 'stopped'
    check(p, 'stops', lambda: (rig.end(juno.id), '')); time.sleep(1); kept(p, was, had)
    check(p, "the user's reaction on her message", lambda: (user_reacts(2, '🎉')['ok'], reactions()))
    was = reactions(); time.sleep(2); rig.kill(); rig.start(); time.sleep(1); p = 'stopped+up'
    kept(p, was, had)
    def resumed():
        o = rig.bus('lookout.open', {}, timeout=200)
        if o['sessionId'] != juno.id: return False, 'another session: %s' % o
        rig.settled(juno.id); ok, sent = say(); mine = '\n'.join(sent) if tools else 'answer-1-kiwi'
        return ok and 'answer-1-kiwi' in mine, 'knows her earlier chat: %s' % ('answer-1-kiwi' in mine)
    old = juno.id
    if check(p, 'lookout.open resumes her', resumed): kept(p, was, chat())
    def fresh():
        o = juno.open(fresh=True)
        prompt = until(lambda: [whole(r) for r in rig.requests() if 'about to be reset' in whole(r)], 60)
        q = [int(n) for n in re.findall(r'question-(\d+)-mango', prompt[-1].split('The conversation, oldest first')[-1])] if prompt else None
        return bool(prompt) and juno.id != old and q == list(range(1, turns + 1)), 'open %s; the wrap-up read questions %s of %d' % (o, q, turns)
    p = 'fresh start'
    check(p, 'the wrap-up reads the whole old chat', fresh); time.sleep(3); rig.settled(juno.id)
    def opening():
        ok, sent = say(); mine = '\n'.join(sent) if tools else message('question-%d-mango' % turns, 'user_message')['text']
        return ok and 'wrap-up-recap' in mine and 'noted-promise' in mine, 'recap: %s, promise: %s' % ('wrap-up-recap' in mine, 'noted-promise' in mine)
    check(p, 'the first message carries the recap', opening)
    new, juno.id = juno.id, old
    kept(p, was, had2 := chat()); check(p, 'the old chat is whole', lambda: (sum('question-' in t for _, t in had2) == turns - 1, len(had2))); juno.id = new


if __name__ == '__main__':
    try: main()
    finally: check.done(rig.root + '/juno.json'); rig.close()
