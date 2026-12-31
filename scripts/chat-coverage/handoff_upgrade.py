#!/usr/bin/env python3
"""Sessions begun on an older build go on after the update: one that ran over
it, one that had ended.   handoff_upgrade.py <provider> [old build's directory]"""
import sys
import rig as shared
from handoff_rig import *

provider, old = sys.argv[1], sys.argv[2] if len(sys.argv) > 2 else '/home/user/covbin/main'
new = shared.BIN
rig = Rig('handoff-upgrade-' + provider); rig.who = provider


def ask(n): return 'ask-%d-mango\nTOOL echo tool-%d-ran\nSAY said-%d-kiwi' % (n, n, n)


def whole(id, *turns):
    """The chat has these turns, each once and in order."""
    text = json.dumps(rig.chat(id)); marks = [m for n in turns for m in ('ask-%d-mango' % n, 'said-%d-kiwi"' % n)]
    at = [text.find(m) for m in marks]
    return -1 not in at and at == sorted(at) and all(text.count('"ask-%d-mango' % n) == 1 for n in turns), rig.chat(id)


def main():
    c = rig.check; shared.BIN = old; rig.start(); rig.phase = 'old build'
    runs, ended = rig.launch(provider, ask(1)), rig.launch(provider, ask(1))
    for id in (runs, ended): c('turn 1', lambda: (rig.has(id, 'said-1-kiwi'), rig.chat(id))); rig.settled(id)
    for id in (runs, ended): rig.say(id, ask(2)); c('turn 2', lambda: (rig.has(id, 'said-2-kiwi'), rig.chat(id))); rig.settled(id)
    rig.end(ended); time.sleep(1)
    rig.restart(); rig.settled(runs); rig.tell('its own restart, the running one', [len(rig.chat(runs)), whole(runs, 1, 2)[0]])
    shared.BIN = new; rig.restart(); rig.settled(runs)
    rig.phase = 'updated'
    c('ran on: chat', lambda: whole(runs, 1, 2))
    rig.say(runs, ask(3)); c('ran on: answers', lambda: (rig.has(runs, 'said-3-kiwi'), rig.chat(runs)[-2:])); rig.settled(runs)
    c('ran on: chat with turn 3', lambda: whole(runs, 1, 2, 3))
    c('ran on: turn 3 shown', lambda: whole(runs, 3))
    c('ended: chat before it is resumed', lambda: whole(ended, 1, 2))
    at = len(rig.requests()); rig.resume(provider, ended); rig.say(ended, ask(3))
    c('ended, resumed: answers', lambda: (rig.has(ended, 'said-3-kiwi'), rig.chat(ended)[-2:])); rig.settled(ended)
    c('ended, resumed: chat', lambda: whole(ended, 1, 2, 3)); c('ended, resumed: turn 3 shown', lambda: whole(ended, 3))
    c('ended, resumed: the agent remembers', lambda: ('said-1-kiwi' in json.dumps(rig.requests()[at:]) or 'said-1-kiwi' in json.dumps(rig.told()), [r['turns'][-1:] for r in rig.requests()[at:]]))
    rig.phase = 'updated, restarted'; now = [rig.chat(runs), rig.chat(ended)]; rig.restart(); rig.settled(runs)
    c('both chats as before', lambda: ([rig.chat(runs), rig.chat(ended)] == now, [len(x) for x in now] + [len(rig.chat(runs)), len(rig.chat(ended))]))


if __name__ == '__main__':
    try: main()
    finally: rig.close()
