#!/usr/bin/env python3
"""A place kept in a chat (get_conversation's sinceSeq, as an agent or Juno
keeps it) when the engine is killed right after the read: whether what is said
next is all behind it.   pr3_cursor.py claude|codex [seconds from read to kill]"""
from juno_common import *

provider, late = sys.argv[1], float(sys.argv[2]) if len(sys.argv) > 2 else 0
rig = JunoRig('pr3-cursor-' + provider, config=config(summaryProvider='claude'))
check = Checks('kill-' + provider)


def place(id): return json.loads(rig.mcp_call('get_conversation', {'sessionId': id, 'sinceSeq': 0})[1])['seq']


def after(phase, id, at, n):
    for m in (n, n + 1): rig.say(id, 'question-%d-mango\nTOOL echo ran-%d\n%s' % (m, m, long_reply(m))); rig.has(id, 'answer-%d-kiwi' % m); rig.settled(id); time.sleep(1)
    def run():
        got = json.loads(rig.mcp_call('get_conversation', {'sessionId': id, 'sinceSeq': at})[1])
        has = lambda kind, w: any(i['kind'] == kind and w in json.dumps(i) for i in got['items'])
        lost = [k + ' ' + w for m in (n, n + 1) for k, w in (('user_message', 'question-%d-mango' % m), ('tool_use', 'ran-%d' % m), ('assistant_text', 'answer-%d-kiwi' % m)) if not has(k, w)]
        return not lost, 'place %d, now %d; not behind it: %s' % (at, place(id), lost)
    check(phase, 'all that is said next is behind the place', run)


def main():
    rig.start(); n = 2
    id = rig.launch(provider, 'question-1-mango\nSAY answer-1-kiwi'); rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    for turn in range(2):
        rig.say(id, 'question-%d-mango\n%s' % (n, long_reply(n))); rig.has(id, 'word-29'); rig.settled(id); time.sleep(late if turn else 0)
        at = place(id); rig.kill(); rig.start(); rig.settled(id); time.sleep(1); check.note('read, killed', 'place, then', (at, place(id))); after('read, killed', id, at, n + 1); n += 3
    rig.say(id, 'question-%d-mango\nSLOW 6\n%s %s' % (n, long_reply(n), ' '.join('more-%d' % i for i in range(150)))); time.sleep(4)
    at = place(id); time.sleep(late); rig.kill(); rig.start(); rig.has(id, 'more-149'); rig.settled(id); time.sleep(1); check.note('read in an answer', 'place, then', (at, place(id))); after('read in an answer', id, at, n + 1)


if __name__ == '__main__':
    try: main()
    finally: check.done(rig.root + '/juno.json'); rig.close()
