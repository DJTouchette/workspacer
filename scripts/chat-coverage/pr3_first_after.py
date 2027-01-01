#!/usr/bin/env python3
"""The first message after an engine restart or a resume: fork from it, undo
it.   pr3_first_after.py claude|codex"""
import sys
from handoff_rig import *

provider = sys.argv[1]
rig = Rig('pr3-first-after-' + provider); rig.who = provider


def ask(n): return 'ask-%d-mango\nSAY said-%d-kiwi' % (n, n)
def said(id): return [str(t).split('\n')[0] for k, t in rig.chat(id) if k in ('user_message', 'assistant_text')]
def want(*ns): return [w for n in ns for w in ('ask-%d-mango' % n, 'said-%d-kiwi' % n)]
def mid(id, n): i = next(i for i in rig.items(id) if i['kind'] == 'user_message' and i['text'].startswith('ask-%d-' % n)); return i.get('uuid') or i.get('message_id')
def turn(id, n): rig.say(id, ask(n)); rig.check('turn %d' % n, lambda: (rig.has(id, 'said-%d-kiwi' % n, 40), rig.chat(id)[-3:])); rig.settled(id)


def both(id, n, *kept):
    r = rig.tried(lambda: rig.bus('launch.fork', {'sessionId': id, 'atMessageId': mid(id, n)})); f = isinstance(r, dict) and r.get('sessionId')
    if rig.check('fork from message %d' % n, lambda: (bool(f), r)): rig.settled(f); time.sleep(1); rig.check('it has what came before', lambda: (said(f) == want(*kept), said(f)))
    if provider == 'claude': return
    r = rig.tried(lambda: rig.bus('sessions.revert', {'sessionId': id, 'userMessageId': mid(id, n)})); time.sleep(1)
    rig.check('undo from message %d' % n, lambda: (said(id) == want(*kept), [str(r)[:200], said(id)]))


def main():
    rig.start(); id = rig.launch(provider, ask(1)); rig.has(id, 'said-1-kiwi'); rig.settled(id); turn(id, 2)
    rig.phase = 'killed+up'; rig.restart(); rig.settled(id); turn(id, 3); both(id, 3, 1, 2)
    rig.phase = 'resumed'; rig.end(id); time.sleep(1); rig.resume(provider, id); turn(id, 4); both(id, 4, *((1, 2, 3) if 'said-3-kiwi' in said(id) else (1, 2)))
    rig.phase = 'second one'; rig.end(id); time.sleep(1); rig.resume(provider, id); turn(id, 5); turn(id, 6); k = tuple(int(w[4]) for w in said(id) if w.startswith('ask')); both(id, 6, *k[:-1]); both(id, 5, *k[:-2])


if __name__ == '__main__':
    try: main()
    finally: rig.close()
