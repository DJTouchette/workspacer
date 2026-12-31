#!/usr/bin/env python3
"""A stopped chat goes on: resumed with a message, by a message to a paused
session, and when the provider's own conversation is gone.
handoff_resume.py <provider> [transport]"""
import sys
from handoff_rig import *

provider = sys.argv[1]
more = {'transport': sys.argv[2]} if len(sys.argv) > 2 else {}
rig = Rig('handoff-resume-' + '-'.join(sys.argv[1:3])); rig.who = '-'.join(sys.argv[1:3])


def ask(n): return 'ask-%d-mango\nTOOL echo tool-%d-ran\nSAY said-%d-kiwi' % (n, n, n)


def whole(id, turns, before=None):
    """Every turn once and in order; what was there keeps its place."""
    items = rig.items(id)
    seen = [(i['kind'], n) for i in items for n in range(1, turns + 1)
            if i['kind'] == 'user_message' and 'ask-%d-' % n in i['text'] or i['kind'] == 'assistant_text' and 'said-%d-' % n in i['text']]
    want = [(k, n) for n in range(1, turns + 1) for k in ('user_message', 'assistant_text')]
    if seen != want: return False, dict(seen=seen, all=[(i['kind'], str(i.get('text') or i.get('name') or i.get('content'))[:90]) for i in items])
    calls = [i for i in items if i['kind'] == 'tool_use']; results = [i for i in items if i['kind'] == 'tool_result']
    if (len(calls), len(results)) != (turns, turns): return False, 'tool calls %d, results %d of %d turns: %s' % (len(calls), len(results), turns, [c.get('id') for c in calls])
    return True, ''


def place(id): r = rig.http('GET', '/sessions/%s/conversation' % id)[1]; return {k: r.get(k) for k in ('epoch', 'last_seq', 'seq', 'first_seq', 'window_first_seq')}
def ids(id):
    s, r = rig.http('GET', '/sessions/%s/conversation' % id)
    return r.get('ids') or [i.get('id_seq') for i in r['items']]


def remembers(since, n, *before):
    """The agent's own memory: the model's request (or the stand-in) for turn n has the turns before."""
    if provider in STAND_IN:
        t = [t for t in rig.told() if 'ask-%d-' % n in t.get('prompt', '')]
        return bool(t) and all(b in t[-1]['remembers'] for b in before), t[-1:] and t[-1]['remembers'][-300:]
    asked = [r for r in rig.requests(since) if any('ask-%d-' % n in t for _, t in r['turns'])]
    return bool(asked) and all(b in json.dumps(asked[0]['turns']) for b in before), [(r, t[:80]) for r, t in asked[0]['turns']][-8:] if asked else 'the model never saw it'


def goes_on(id, n, how):
    """Turn n by `how`; the whole chat after it."""
    at, was = len(rig.requests()), place(id)
    said = rig.tried(how); rig.tell('reply', said)
    if not rig.check('goes on in the same session', lambda: (rig.has(id, 'said-%d-kiwi' % n, 45), dict(reply=said, chat=rig.chat(id)[-3:], row=rig.row(id).get('mode')))): return False
    rig.settled(id)
    rig.check('chat whole, nothing twice', lambda: whole(id, n))
    now = place(id); rig.tell('place', [was, now])
    rig.check('sequence counts on', lambda: ((now['last_seq'] or now['seq'] or 0) > (was['last_seq'] or was['seq'] or 0), [was, now]))
    rig.check('the agent remembers', lambda: remembers(at, n, *['ask-%d-' % k for k in range(1, n)], *['said-%d-kiwi' % k for k in range(1, n)]))
    return True


def main():
    c = rig.check
    rig.start(); rig.phase = 'running'
    id = rig.launch(provider, ask(1), **more); c('turn one', lambda: (rig.has(id, 'said-1-kiwi'), rig.chat(id))); rig.settled(id)
    rig.say(id, ask(2)); c('turn two', lambda: (rig.has(id, 'said-2-kiwi'), rig.chat(id))); rig.settled(id)
    c('chat whole', lambda: whole(id, 2))
    rig.phase = 'killed+up'; rig.restart(); rig.settled(id); c('chat whole', lambda: whole(id, 2))
    goes_on(id, 3, lambda: rig.say(id, ask(3)))
    rig.phase = 'stopped'; rig.end(id); time.sleep(1); c('chat whole', lambda: whole(id, 3))
    rig.tell('message to a stopped session', rig.tried(lambda: rig.say(id, 'ask-nobody-mango')))
    goes_on(id, 4, lambda: rig.launch(provider, ask(4), resume=id, **more))
    rig.phase = 'stopped+up'; rig.end(id); time.sleep(1); rig.restart(); c('chat whole', lambda: whole(id, 4))
    goes_on(id, 5, lambda: rig.launch(provider, ask(5), resume=id, **more))
    rig.phase = 'paused'; rig.stop(); time.sleep(1); rig.start(); time.sleep(2)
    row = rig.row(id); rig.tell('row after a clean restart', {k: row.get(k) for k in ('mode', 'stop_reason', 'stopped_by', 'end_reason')})
    c('chat whole', lambda: whole(id, 5))
    if row.get('mode') == 'stopped':
        rig.tell('plain message', rig.tried(lambda: rig.say(id, 'ask-nobody-mango')))
    if row.get('mode') == 'stopped':
        # The hub starts neither Pi nor OpenCode, so it cannot resume one either.
        if not goes_on(id, 6, lambda: rig.bus('sessions.sendMessage', {'sessionId': id, 'text': ask(6), 'resumePaused': True})):
            rig.phase = 'paused, engine'; goes_on(id, 6, lambda: rig.launch(provider, ask(6), resume=id, **more))
    else: goes_on(id, 6, lambda: rig.say(id, ask(6)))
    rig.phase = 'files gone'; rig.end(id); time.sleep(1); rig.kill(); rig.lose(provider); rig.start()
    c('chat whole', lambda: whole(id, 6))
    at = len(rig.requests())
    rig.tell('reply', rig.tried(lambda: rig.launch(provider, ask(7), resume=id, **more)))
    if c('goes on in the same session', lambda: (rig.has(id, 'said-7-kiwi', 30), rig.chat(id)[-3:])):
        rig.settled(id); c('chat whole, nothing twice', lambda: whole(id, 7))
        new = [i for i in rig.items(id)][-8:]
        remembered = remembers(at, 7, 'ask-1-')
        rig.tell('the agent still remembers', remembered[0])
        if not remembered[0]: c('a notice says it started fresh', lambda: (any(i['kind'] == 'assistant_text' and 'said-' not in i['text'] or i['kind'] == 'assistant_notice' for i in new), [(i['kind'], str(i.get('text'))[:200]) for i in new]))
    rig.tell('end of the chat', [(k, str(t)[:200]) for k, t in rig.chat(id)[-6:]])


if __name__ == '__main__':
    try: main()
    finally: rig.close()
