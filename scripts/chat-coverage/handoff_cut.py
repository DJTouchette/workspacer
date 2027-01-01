#!/usr/bin/env python3
"""Fork, revert, rewind, compact and the turns' file changes, per provider:
who offers them, what a refusal says, and what the chat shows afterwards.
handoff_cut.py <provider>"""
import sys
from handoff_rig import *

provider = sys.argv[1]
rig = Rig('handoff-cut-' + provider); rig.who = provider
HAS = provider in ('claude', 'codex')
FILE = rig.project + '/turn-%d.txt'


# The sleep: a real model takes a while, and the state before the turn is captured meanwhile.
def ask(n): return 'ask-%d-mango\nTOOL sleep 1.5\n%s\nSAY said-%d-kiwi' % (n, edits(provider, FILE % n), n)
def said(id): return [w for k, t in rig.chat(id) for n in range(1, 10) for w in ('ask-%d-mango' % n, 'said-%d-kiwi' % n) if k in ('user_message', 'assistant_text') and w in str(t) and str(t).startswith(w)]
def want(*ns): return [w for n in ns for w in ('ask-%d-mango' % n, 'said-%d-kiwi' % n)]
def user(id, n): return next(i for i in rig.items(id) if i['kind'] == 'user_message' and 'ask-%d-' % n in i['text'])
def model_saw(since, mark, *texts):
    asked = [r for r in rig.requests(since) if any(mark in t for _, t in r['turns'])]
    if not asked: return None, 'no request with ' + mark
    text = json.dumps(asked[0]['turns']); return {t: t in text for t in texts}


def turn(id, n):
    rig.say(id, ask(n)); rig.check('turn %d' % n, lambda: (rig.has(id, 'said-%d-kiwi' % n), rig.chat(id)[-3:])); rig.settled(id)


def changes(id, turns):
    """The turns' file changes, and their place in the chat."""
    def listed():
        end = time.time() + 15
        while True:
            r = rig.bus('sessions.checkpoints', {'sessionId': id})
            t = r.get('turns', [])
            if len(t) >= turns or time.time() > end: return r
            time.sleep(0.5)
    r = rig.tried(listed)
    if not rig.check('checkpoints: one a turn', lambda: (len(r['turns']) == turns, r)): return
    rig.tell('a checkpoint', r['turns'][-1])
    def anchors():
        items = rig.items(id); import datetime
        ms = lambda i: int(datetime.datetime.fromisoformat(i['timestamp'].replace('Z', '+00:00')).timestamp() * 1000)
        out = []
        for t in sorted(r['turns'], key=lambda t: t['turn']):
            at = t.get('anchorAt') or t.get('anchor_at')
            # As a client places it: after the last item that is not later.
            before = [i for i in items if i.get('timestamp') and at and ms(i) <= at]
            here = [w for i in before for n in range(1, 10) for w in ['ask-%d-' % n] if i['kind'] == 'user_message' and w in i['text']]
            out.append((t['turn'], here[-1:], (before[-1]['kind'], str(before[-1].get('text'))[:20]) if before else None))
        return [h for _, h, _ in out] == [['ask-%d-' % n] for n in range(1, turns + 1)], out
    rig.check('checkpoints: placed at their turn in the chat', anchors)
    for t in r['turns']:
        d = rig.tried(lambda: rig.bus('sessions.turnDiff', {'sessionId': id, 'turn': t['turn']}))
        rig.check('turnDiff of turn %d' % t['turn'], lambda: holds(d, 'turn-%d.txt' % t['turn']))


def refusals(id):
    """What a provider that cannot says."""
    m = 'x'; r = user(id, 2); m = r.get('uuid') or r.get('message_id') or 'x'
    for what, call in {'fork': lambda: rig.bus('launch.fork', {'sessionId': id}), 'fork at a message': lambda: rig.bus('launch.fork', {'sessionId': id, 'atMessageId': m}),
                       'revert': lambda: rig.bus('sessions.revert', {'sessionId': id, 'userMessageId': m}), 'rewindFiles': lambda: rig.bus('sessions.rewindFiles', {'sessionId': id, 'userMessageId': m, 'preview': True}),
                       'compact': lambda: rig.bus('sessions.compact', {'sessionId': id})}.items():
        before = rig.chat(id); r = rig.tried(call); rig.tell(what, r)
        if what == 'compact' and isinstance(r, dict) and r.get('ok'):  # an ACP agent takes `/compact`
            time.sleep(3); rig.settled(id); rig.check('compact: the chat keeps what was said', lambda: (rig.chat(id)[:len(before)] == before, rig.chat(id)[-3:])); rig.tell('compact: what it added', rig.chat(id)[len(before):]); continue
        rig.check(what + ': refused with a reason', lambda: (str(r).startswith('REFUSED') or r.get('ok') is False, r))
        rig.check(what + ': the chat is as it was', lambda: (rig.chat(id) == before, rig.chat(id)[-2:]))


def fork(id, before, kept, compacted=False):
    """A fork (before user message `before`), its chat, and its agent's memory."""
    what = 'fork at %d' % before if before else 'fork'
    p = {'sessionId': id}
    if before: p['atMessageId'] = user(id, before).get('uuid') or user(id, before).get('message_id')
    source = said(id); at = len(rig.requests())
    r = rig.tried(lambda: rig.bus('launch.fork', p))
    if not rig.check(what + ': starts', lambda: (isinstance(r, dict) and bool(r.get('sessionId')), r)): return None
    new = r['sessionId']; rig.settled(new); time.sleep(1)
    rig.check(what + ': shows the chat so far', lambda: (said(new) == want(*kept), said(new)))
    rig.say(new, 'ask-9-mango\nSAY said-9-kiwi'); rig.check(what + ': goes on', lambda: (rig.has(new, 'said-9-kiwi'), rig.chat(new)[-3:])); rig.settled(new)
    if not compacted: rig.check(what + ': its agent knows just that', lambda: (lambda s: ((not isinstance(s, tuple)) and all(s['said-%d-kiwi' % n] == (n in kept) for n in (1, 2, 3)), s))(model_saw(at, 'ask-9-', 'said-1-kiwi', 'said-2-kiwi', 'said-3-kiwi')))
    rig.check(what + ': the source is as it was', lambda: (said(id) == source, said(id)))
    return new


def main():
    rig.start(); rig.phase = 'running'
    id = rig.launch(provider, ask(1)); rig.check('turn 1', lambda: (rig.has(id, 'said-1-kiwi'), rig.chat(id))); rig.settled(id)
    turn(id, 2); turn(id, 3); time.sleep(2)
    changes(id, 3)
    if not HAS:
        refusals(id)
        rig.phase = 'killed+up'; rig.restart(); rig.settled(id); changes(id, 3)
        rig.phase = 'stopped'; rig.end(id); time.sleep(1); refusals(id); changes(id, 3)
        rig.phase = 'stopped+up'; rig.restart(); refusals(id); changes(id, 3); return
    whole = fork(id, None, (1, 2, 3)); part = fork(id, 2, (1,))
    rig.phase = 'killed+up'; rig.restart(); rig.settled(id)
    for new, kept, what in ((whole, (1, 2, 3, 9), 'fork'), (part, (1, 9), 'fork at 2')):
        if new: rig.check(what + ': chat after a restart', lambda: (said(new) == want(*kept), said(new)))
    changes(id, 3)
    fork(id, None, (1, 2, 3)); part = fork(id, 3, (1, 2))
    if part:
        rig.end(part); time.sleep(1); rig.check('fork at 3: chat when stopped', lambda: (said(part) == want(1, 2, 9), said(part)))
    r = user(id, 3); m = r.get('uuid') or r.get('message_id')
    rig.tell('user message 3', r)
    if provider == 'claude':
        v = rig.tried(lambda: rig.bus('sessions.rewindFiles', {'sessionId': id, 'userMessageId': m, 'preview': True})); rig.tell('rewindFiles preview', v)
        v = rig.tried(lambda: rig.bus('sessions.rewindFiles', {'sessionId': id, 'userMessageId': m, 'preview': False})); rig.tell('rewindFiles', v)
        rig.check('rewindFiles: turn 3 is undone, 2 is not', lambda: (not os.path.exists(FILE % 3) and os.path.exists(FILE % 2), v))
        rig.check('rewindFiles: the chat is as it was', lambda: (said(id) == want(1, 2, 3), said(id)))
    rig.tell('revert', rig.tried(lambda: rig.bus('sessions.revert', {'sessionId': id, 'userMessageId': m})))
    if provider == 'codex':
        # The message is from before the restart; then one of this life.
        rig.check('revert of a message from before the restart', lambda: (said(id) == want(1, 2), said(id)))
        if said(id) != want(1, 2): kept = (1, 2, 3)
        else: kept = (1, 2)
        turn(id, 4); at = len(rig.requests())
        r = user(id, 4); m = r.get('uuid') or r.get('message_id')
        rig.tell('revert', rig.tried(lambda: rig.bus('sessions.revert', {'sessionId': id, 'userMessageId': m}))); time.sleep(1)
        rig.check('revert: the chat ends before it', lambda: (said(id) == want(*kept), said(id)))
        turn(id, 5)
        rig.check('revert: the agent forgot it too', lambda: (lambda s: ((not isinstance(s, tuple)) and s == {'said-1-kiwi': True, 'said-4-kiwi': False}, s))(model_saw(at, 'ask-5-', 'said-1-kiwi', 'said-4-kiwi')))
        rig.restart(); rig.settled(id); rig.check('revert: chat after a restart', lambda: (said(id) == want(*kept, 5), said(id)))
        rig.end(id); time.sleep(1); rig.restart(); rig.check('revert: chat stopped, after a restart', lambda: (said(id) == want(*kept, 5), said(id)))
        rig.check('revert: hand-off without it', lambda: lacks_(rig.brief(id)[2], 'said-4-kiwi'))
        rig.check('revert: search without it', lambda: lacks_(rig.bus('sessions.search', {'query': 'said-4-kiwi'}), id))
        rig.resume(provider, id); at = len(rig.requests()); turn(id, 6)
        rig.check('revert: the agent has what came after it, too', lambda: (lambda s: ((not isinstance(s, tuple)) and s == {'said-1-kiwi': True, 'said-4-kiwi': False, 'said-5-kiwi': True}, s))(model_saw(at, 'ask-6-', 'said-1-kiwi', 'said-4-kiwi', 'said-5-kiwi')))
        # A chat of its own for the rest: this one is wrong after its revert.
        for n in (1, 2, 3): os.path.exists(FILE % n) and os.remove(FILE % n)
        id = rig.launch(provider, ask(1)); rig.has(id, 'said-1-kiwi'); rig.settled(id); turn(id, 2); turn(id, 3)
    before = said(id)
    rig.phase = 'compacted'; v = rig.tried(lambda: rig.bus('sessions.compact', {'sessionId': id}, timeout=120)); rig.tell('compact', v); time.sleep(4); rig.settled(id)
    rig.check('compact: accepted', lambda: (isinstance(v, dict) and v.get('ok') is not False, v))
    rig.check('compact: the chat still has everything', lambda: ([s for s in said(id)] == before, said(id)))
    rig.check('compact: the chat has the mark', lambda: ('compaction' in [i['kind'] for i in rig.items(id)], [(i['kind'], str(i.get('text'))[:60]) for i in rig.items(id)][-5:]))
    rig.restart(); rig.settled(id); rig.check('compact: chat after a restart', lambda: (said(id) == before, said(id)))
    rig.check('compact: the mark after a restart', lambda: ('compaction' in [i['kind'] for i in rig.items(id)], [i['kind'] for i in rig.items(id)][-8:]))
    rig.end(id); time.sleep(1); rig.phase = 'stopped'
    changes(id, len(set(before)) // 2)
    rig.check('chat', lambda: (said(id) == before, said(id)))
    if provider == 'codex':
        r = rig.tried(lambda: rig.bus('launch.fork', {'sessionId': id, 'atMessageId': user(id, 2).get('uuid') or user(id, 2).get('message_id')})); rig.tell('fork at a message of a stopped session', r)
    else: fork(id, 2, (1,))
    fork(id, None, (1, 2, 3) if provider == 'claude' else (1, 2) if 'said-3-kiwi' not in before else (1, 2, 3), compacted=True)


def lacks_(text, *words):
    text = text if isinstance(text, str) else json.dumps(text); there = [w for w in words if w in text]; return not there, there


if __name__ == '__main__':
    try: main()
    finally: rig.close()
