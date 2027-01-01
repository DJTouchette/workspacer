#!/usr/bin/env python3
"""The engine is killed while an agent is in the middle of its answer: is the
answer whole, once and in one piece for everybody who reads the last reply?
agents_midreply.py [provider ...]"""
from agents_lib import *

rig, table = AgentsRig('agents-midreply'), Table('agents_midreply')
SAID = 'one two three four five six seven eight nine ten'


def look(id, p, phase, word):
    want = SAID + ' ' + word
    def item():
        texts = [t for k, t in rig.chat(id) if k == 'assistant_text']
        return texts[-1:] == [want] and sum('one two' in t for t in texts if word in t) == 1, 'chat ends %s' % rig.chat(id)[-6:]
    table.check('the answer is one whole item', p, phase, item)
    table.check('get_conversation lastMessage', p, phase, lambda: holds(rig.mcp_call('get_conversation', {'sessionId': id, 'lastMessage': True}), want))
    table.check('logs --last', p, phase, lambda: holds((lambda r: r.stdout + r.stderr)(rig.cli('logs', id, '--last')), want))


def main():
    rig.start()
    for p in sys.argv[1:] or PROVIDERS:
        id = rig.launch(p, 'SAY hello'); rig.has(id, 'hello'); rig.settled(id)
        rig.say(id, 'question\nSLOW 12\nSAY %s end-a-%s' % (SAID, p)); time.sleep(6)
        rig.kill(); time.sleep(1); rig.start()
        rig.has(id, 'end-a-' + p, 40); rig.settled(id); time.sleep(2)
        look(id, p, 'killed mid-reply', 'end-a-' + p)
        rig.restart(); time.sleep(2)
        look(id, p, 'restarted', 'end-a-' + p)
        rig.end(id); time.sleep(1)
        look(id, p, 'stopped', 'end-a-' + p)
    table.save(rig)


if __name__ == '__main__':
    try: main()
    finally: rig.close()
