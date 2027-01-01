#!/usr/bin/env python3
"""The provider's files are gone: a fork, a chat with an undo, and one after
another is opened again. What the user is told, and whether the chat still
reads and can be handed on.   pr3_gone.py claude|codex"""
import sys
from handoff_rig import *

provider = sys.argv[1]; other = 'codex' if provider == 'claude' else 'claude'
rig = Rig('pr3-gone-' + provider); rig.who = provider
def ask(n): return 'ask-%d-mango\nSAY said-%d-kiwi' % (n, n)
def said(id): return [str(t).split('\n')[0] for k, t in rig.chat(id) if k in ('user_message', 'assistant_text')]
def want(*ns): return [w for n in ns for w in ('ask-%d-mango' % n, 'said-%d-kiwi' % n)]
def turn(id, n): rig.say(id, ask(n)); rig.check('turn %d' % n, lambda: (rig.has(id, 'said-%d-kiwi' % n, 40), rig.chat(id)[-3:])); rig.settled(id)


def again(id, what, old, n):
    rig.phase = what; rig.check('chat reads', lambda: (said(id) == old, said(id))); rig.check('hand-off', lambda: in_order(rig.brief(id)[2], *old))
    at = len(rig.requests()); rig.tell('resume', rig.tried(lambda: rig.launch(provider, ask(n), resume=id)))
    ok = rig.check('answers', lambda: (rig.has(id, 'said-%d-kiwi' % n, 20), rig.chat(id)[-2:])); time.sleep(1)
    if ok: rig.check('the agent remembers, or the chat says it does not', lambda: (rig.heard(at, 'said-1-kiwi', 'ask-%d-' % n) or len(said(id)) > len(old) + 2, said(id)[-4:]))
    else:
        rig.tell('told', rig.chat(id)[len(old):]); rig.tell('row', {k: rig.row(id).get(k) for k in ('mode', 'stop_reason', 'end_reason')}); rig.tell('another message', rig.tried(lambda: rig.say(id, ask(n + 1)))); time.sleep(4); rig.tell('told', rig.chat(id)[len(old):])
    rig.check('old part still there', lambda: (said(id)[:len(old)] == old, said(id)))
    b = rig.bus('launch.handoffBrief', {'sessionId': id})['path']; at = len(rig.requests())
    new = rig.launch(other, takeover(b) + '\nTOOL cat %s\nSAY took-over-kiwi' % (b[:-3] + '-transcript.md'), continuesFrom=id); rig.check('handed to ' + other, lambda: (rig.has(new, 'took-over-kiwi') and rig.heard(at, LEAD, old[0], old[-1]), rig.chat(new)[-2:]))


rig.start()
try:
    id = rig.launch(provider, ask(1)); rig.has(id, 'said-1-kiwi'); rig.settled(id); turn(id, 2)
    f = rig.bus('launch.fork', {'sessionId': id})['sessionId']; rig.settled(f); turn(f, 3)
    ids = [(f, want(1, 2, 3), 'fork')]
    if provider == 'codex':
        turn(id, 4); i = [i for i in rig.items(id) if i['kind'] == 'user_message'][-1]; rig.bus('sessions.revert', {'sessionId': id, 'userMessageId': i['uuid']}); time.sleep(1); turn(id, 5); ids.append((id, want(1, 2, 5), 'undone'))
        g = rig.bus('launch.fork', {'sessionId': id})['sessionId']; rig.settled(g); turn(g, 6); ids.append((g, want(1, 2, 5, 6), 'fork of the undone'))
    else: ids.append((id, want(1, 2), 'source'))
    time.sleep(2); [rig.end(i[0]) for i in ids]; time.sleep(2); rig.kill(); rig.lose(provider); rig.start()
    for n, (i, old, what) in enumerate(ids): again(i, what, old, 7 + 2 * n)
finally: rig.close()
