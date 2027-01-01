#!/usr/bin/env python3
"""A chat longer than what the engine keeps in memory (5000 items) is handed
off whole, goes on and is found.   handoff_long.py  (handoff_agent.py, a stand-in)"""
from handoff_rig import *

N = 4000
rig = Rig('handoff-long'); rig.who = 'mine, long'


def look(id, last):
    r, brief, whole = rig.brief(id)
    rig.check('transcript: the first words and the last', lambda: in_order(whole, 'ask-1-mango', 'said-1-kiwi', last))
    rig.check('transcript: every tool call', lambda: (all('step-%d-of-many' % n in whole for n in range(N)), [sum('[tool] step' in l for l in whole.splitlines()), whole[:600]]))
    rig.check('transcript: does not say something is missing', lambda: ('no longer available' not in whole, whole[:500]))
    rig.check('brief: the first request', lambda: holds(brief, 'ask-1-mango'))
    rig.check('search finds the first answer', lambda: holds(rig.bus('sessions.search', {'query': 'said-1-kiwi'}), id))
    rig.check('find: the first answer', lambda: holds(rig.bus('sessions.find', {'sessionId': id, 'query': 'said-1-kiwi'}), 'said-1-kiwi'))


def main():
    rig.start(); rig.phase = 'running'
    id = rig.launch('mine', 'ask-1-mango\nSAY said-1-kiwi'); rig.has(id, 'said-1-kiwi'); rig.settled(id)
    rig.say(id, 'ask-2-mango\nMANY %d\nSAY said-2-kiwi' % N); rig.check('long turn', lambda: (rig.has(id, 'said-2-kiwi', 90), rig.chat(id)[-2:])); rig.settled(id)
    look(id, 'said-2-kiwi')
    rig.phase = 'killed+up'; rig.restart(); rig.settled(id); look(id, 'said-2-kiwi')
    rig.end(id); time.sleep(1); rig.phase = 'stopped'; look(id, 'said-2-kiwi')
    rig.restart(); rig.phase = 'stopped+up'; look(id, 'said-2-kiwi')
    rig.launch('mine', 'ask-3-mango\nSAY said-3-kiwi', resume=id); rig.phase = 'resumed'; rig.check('goes on', lambda: (rig.has(id, 'said-3-kiwi'), rig.chat(id)[-2:])); rig.settled(id)
    look(id, 'said-3-kiwi')
    whole, page = 0, rig.http('GET', '/sessions/%s/conversation?limit=1000' % id)[1]
    whole = len(page['items'])
    while page['window_first_seq'] > page['first_seq']:
        page = rig.http('GET', '/sessions/%s/conversation?limit=1000&before=%d' % (id, page['window_first_seq']))[1]; whole += len(page['items'])
    rig.check('paged back: every item once', lambda: (sum([whole]) >= 2 * N + 6 and whole <= 2 * N + 10, whole))


if __name__ == '__main__':
    try: main()
    finally: rig.close()
