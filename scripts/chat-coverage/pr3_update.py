#!/usr/bin/env python3
"""Places kept in a chat by an older build, after the update: Juno's catch-up,
her recap and reactions, get_conversation's sinceSeq. One thread runs on over
the update, one is stopped.   COV_OLD=<its binaries> pr3_update.py claude|codex"""
import rig as rig_module
from juno_common import *

provider = sys.argv[1]
NEW = rig_module.BIN; rig_module.BIN = os.environ['COV_OLD']
rig = JunoRig('pr3-update-' + provider, config=config(summaryProvider='claude'))
check = Checks('update-' + provider)
turns, last = {}, {}


def turn(id, resume=False):
    turns[id] += 1; n = turns[id]; text = 'question-%d-mango\nTOOL echo ran-$((1000+%d))\nSLOW 1\n%s' % (n, n, long_reply(n))
    rig.launch(provider, text, resume=id) if resume else rig.say(id, text)
    if not rig.has(id, 'answer-%d-kiwi' % n, 90): raise RuntimeError('turn %d: %s' % (n, rig.chat(id)[-3:]))
    rig.settled(id); time.sleep(1)


def seq(id): return json.loads(rig.mcp_call('get_conversation', {'sessionId': id, 'sinceSeq': 0})[1])['seq']


def catch_up(phase, id, want):
    def run():
        since = len(rig.requests()); reply = juno.catch_up(id); p = summaries(rig, since)
        if not p: return not want, 'no summary was written'
        heading, got = new_requests(p[-1]); gap = re.findall(r'\(About \d+ earlier conversation entries were not read.\)', p[-1])
        return got == want, 'reads requests %s (%r), new are %s; last reply %s; %s' % (got, heading, want, newest_reply(p[-1])[-1:], gap or 'and says nothing of a gap')
    check(phase, 'catch-up of turns %s' % want, run)


def since(phase, id, at, new):
    def run():
        text = rig.mcp_call('get_conversation', {'sessionId': id, 'sinceSeq': at})[1]
        lost = [n for n in new if 'question-%d-mango' % n not in text or 'answer-%d-kiwi' % n not in text.replace('SAY answer-', '')]
        return not lost, 'place %d, now %d; turns not behind it: %s' % (at, seq(id), lost)
    check(phase, 'get_conversation from the old place has turns %s' % new, run)


def main():
    global juno
    rig.start(); juno = Juno(rig); rig.settled(juno.id)
    live = rig.launch(provider, 'question-1-mango\nSLOW 1\n' + long_reply(1)); off = rig.launch(provider, 'question-1-mango\nSLOW 1\n' + long_reply(1))
    calm = rig.launch(provider, 'question-1-mango\nSLOW 1\n' + long_reply(1))
    for id in (live, off, calm): turns[id] = 1; rig.has(id, 'word-29', 90); rig.settled(id); turn(id); turn(id); juno.catch_up(id)
    rig.say(juno.id, 'hello-juno\nSAY juno-said-one'); rig.has(juno.id, 'juno-said-one'); rig.settled(juno.id)
    rig.bus('sessions.react', {'sessionId': juno.id, 'messageId': next(i for i in rig.items(juno.id) if i.get('text') == 'juno-said-one')['message_id'], 'emoji': '👍'})
    rig.end(off); time.sleep(3); place = {id: seq(id) for id in (live, off, calm)}; whole_chat = {id: [c for c in rig.chat(id) if c[0] in ('user_message', 'assistant_text')] for id in (live, off, juno.id)}
    rig.kill(); rig_module.BIN = NEW; rig.start(); rig.settled(live); rig.settled(juno.id); time.sleep(2)
    for name, id in (('running', live), ('stopped', off), ('Juno', juno.id)):
        check(name, 'the chat is the same', lambda: ([c for c in rig.chat(id) if c[0] in ('user_message', 'assistant_text')] == whole_chat[id], rig.chat(id)[-3:]))
    def reacted():
        r = rig.bus('sessions.conversation', {'sessionId': juno.id}); at = [x['message_id'] for x in (r.get('reactions') or {}).get('items', [])]
        return [i['text'] for i in r['items'] if i.get('message_id') in at] == ['juno-said-one'], at
    check('Juno', 'the reaction is on its message', reacted)
    for name, id in (('running', live), ('stopped', off)):
        check.note(name, 'the place, then', (place[id], seq(id)))
        catch_up(name, id, []); turn(id, name == 'stopped'); since(name, id, place[id], [4]); catch_up(name, id, [4]); at = seq(id)
        turn(id); turn(id); since(name, id, at, [5, 6]); catch_up(name, id, [5, 6])
    # A place nobody touched for some turns after the update.
    other = calm; rig.end(off); rig.settled(calm)
    def passed():
        text = rig.mcp_call('get_conversation', {'sessionId': other, 'sinceSeq': place[other]})[1]
        seen = [n for n in range(4, turns[other] + 1) if 'question-%d-mango' % n in text]
        return seen == list(range(4, turns[other] + 1)), 'place %d, now %d: shows turns %s of 4 to %d' % (place[other], seq(other), seen, turns[other])
    while seq(other) <= place[other] + 20 and turns[other] < 30: turn(other)
    check('running', 'the old place, once passed again', passed); catch_up('running', other, list(range(4, turns[other] + 1)))


if __name__ == '__main__':
    try: main()
    finally: check.done(rig.root + '/juno.json'); rig.close()
