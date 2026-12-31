#!/usr/bin/env python3
"""notify_when {on: finished}, armed by a Claude Code session on a session of
each provider: is the last reply in the message the one of the turn that ended,
also when the engine is killed in that turn.   agents_notify.py [provider ...]"""
from agents_lib import *

rig, table = AgentsRig('agents-notify'), Table('agents_notify')


def main():
    rig.start()
    boss = rig.launch('claude', 'SAY ready'); rig.has(boss, 'ready'); rig.settled(boss)
    def round(id, p, phase, slow, kill=None):
        n = len(rig.chat(boss)); word = '%s-%s-%s' % (phase, slow, p)
        shot(rig, boss, 'CALL notify_when ' + json.dumps({'sessionId': id, 'on': ['finished']}))
        rig.say(id, 'SLOW %s\nSAY note-of-%s' % (slow, word))
        if kill is not None: time.sleep(kill); rig.restart()
        def first():
            got = [t for k, t in rig.chat(boss)[n:] if k == 'user_message' and 'crossed' in str(t) and id in str(t)]
            return bool(got) and got[0]
        began = time.time(); got = until(first, slow + 60)
        there = rig.has(id, 'note-of-' + word, slow + 40)
        table.check('told once the %s s turn is over, with its reply' % slow, p, phase, lambda: holds(got or 'told nothing in %d s; the reply is in the chat: %s' % (time.time() - began, there), 'note-of-' + word))
        rig.settled(id); rig.settled(boss)
    for p in sys.argv[1:] or PROVIDERS:
        id = rig.launch(p, 'SAY hello'); rig.has(id, 'hello'); rig.settled(id)
        round(id, p, 'running', 7)
        round(id, p, 'running', 0)
        round(id, p, 'killed', 25, kill=5)
        rig.end(id)
    table.save(rig)


if __name__ == '__main__':
    try: main()
    finally: rig.close()
