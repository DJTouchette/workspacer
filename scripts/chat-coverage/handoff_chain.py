#!/usr/bin/env python3
"""A conversation that changed provider more than once: each hand-off carries
every part before it.   handoff_chain.py copilot,claude,codex"""
import sys
from handoff_rig import *

chain = sys.argv[1].split(',')
rig = Rig('handoff-chain-' + '-'.join(chain)); rig.who = '>'.join(c[:4] for c in chain)


def ask(n): return 'ask-%d-mango\nTOOL echo tool-%d-ran\nSAY said-%d-kiwi' % (n, n, n)
WORDS = [w for n in range(1, len(chain) + 1) for w in ('ask-%d-mango' % n, 'said-%d-kiwi' % n)]


def look(ids):
    """The hand-off of the last one."""
    r, brief, whole = rig.brief(ids[-1])
    rig.check('transcript: every part, in order', lambda: in_order(whole, *[x for n, i in enumerate(ids) for x in ('## Session `%s` (%s)' % (i, chain[n]), 'ask-%d-mango' % (n + 1), 'said-%d-kiwi' % (n + 1))]))
    rig.check('transcript: nothing lost', lambda: ('no longer available' not in whole, whole[:600]))
    rig.check('transcript: without the takeovers', lambda: ('**User:**\n' + LEAD not in whole, [l for l in whole.splitlines() if LEAD in l]))
    rig.check('transcript: a tool call a part', lambda: (all(whole.count('echo tool-%d-ran' % n) >= 2 for n in range(1, len(chain) + 1)), [l for l in whole.splitlines() if '[tool]' in l]))
    rig.check('brief: every part', lambda: holds(brief, *WORDS))
    r, brief, _ = rig.brief(ids[-1], 'launch.handoffSummaryBrief'); rig.check('summary brief', lambda: (r.get('ok') and bool(brief), r))
    at = [x for x in rig.requests() if 'You are writing a handoff brief' in json.dumps(x['turns'])]
    if chain[-1] not in ('acp', 'antigravity', 'mine'): rig.check('summary: the model read every part', lambda: holds(at[-1]['turns'], *WORDS))


def main():
    rig.start(); ids = []
    for n, p in enumerate(chain, 1):
        rig.phase = p
        if not ids: id = rig.launch(p, ask(n))
        else:
            path = rig.bus('launch.handoffBrief', {'sessionId': ids[-1]})['path']
            id = rig.launch(p, takeover(path) + '\nTOOL cat %s\nSAY took-over-%d' % (path[:-3] + '-transcript.md', n), continuesFrom=ids[-1])
            rig.check('took over', lambda: (rig.has(id, 'took-over-%d' % n), rig.chat(id))); rig.settled(id)
            rig.check('its row names the one before', lambda: (rig.bus('sessions.snapshot', {'sessionId': id}).get('continuesFrom') == ids[-1], ''))
            if rig.row(ids[-1]).get('mode') != 'stopped': rig.end(ids[-1])
            rig.say(id, ask(n))
        rig.check('answers', lambda: (rig.has(id, 'said-%d-kiwi' % n), rig.chat(id))); rig.settled(id); ids.append(id)
        if n > 1: rig.check('its model has all parts', lambda: rig.heard(0, *WORDS[:2 * n]) if p not in STAND_IN else (all(w in rig.told()[-1].get('remembers', '') for w in WORDS[:2 * n - 2]), rig.told()[-1]))
        if n == 2: rig.restart(); rig.settled(id)
    rig.phase = 'running'; look(ids)
    rig.phase = 'killed+up'; rig.restart(); rig.settled(ids[-1]); look(ids)
    rig.phase = 'stopped'; rig.end(ids[-1]); time.sleep(1); look(ids)
    rig.phase = 'stopped+up'; rig.restart(); look(ids)
    rig.phase = 'files gone'; rig.kill(); [rig.lose(p) for p in chain]; rig.start(); look(ids)
    rig.phase = 'resumed'; rig.launch(chain[-1], 'ask-9-mango\nSAY said-9-kiwi', resume=ids[-1]); rig.has(ids[-1], 'said-9-kiwi'); rig.settled(ids[-1]); look(ids)
    # The first one is deleted: said so, and its brief's name stays.
    rig.phase = 'first deleted'; rig.tell('delete', rig.tried(lambda: rig.bus('sessions.forget', {'sessionId': ids[0]})))
    r, brief, whole = rig.brief(ids[-1])
    rig.check('transcript says it is gone', lambda: ('no longer available' in whole and 'said-2-kiwi' in whole and '## Session `%s`' % ids[0] in whole, whole[:900]))
    rig.check('what was in it is nowhere', lambda: ('**Agent:**\nsaid-1-kiwi' not in whole, ''))


if __name__ == '__main__':
    try: main()
    finally: rig.close()
