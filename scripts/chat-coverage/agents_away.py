#!/usr/bin/env python3
"""A turn that ends while no engine runs: what the next engine says of it, for
those who wait for its end (a job, a title, a parent) and read the last reply.
agents_away.py [provider ...]"""
from agents_lib import *

rig, table = AgentsRig('agents-away'), Table('agents_away')


def main():
    rig.start()
    for p in sys.argv[1:] or PROVIDERS:
        first = rig.launch(p, 'SLOW 5\nSAY first-away-' + p)                    # its first turn
        other = rig.launch(p, 'SAY hello'); rig.has(other, 'hello'); rig.settled(other)
        rig.say(other, 'SLOW 5\nSAY second-away-' + p)                          # a later one
        time.sleep(3); began = time.time() * 1000; rig.kill(); time.sleep(8); rig.start(); time.sleep(8)
        for what, id, word in (('the first turn', first, 'first-away-' + p), ('a later turn', other, 'second-away-' + p)):
            row = rig.row(id)
            table.check(what + ': the reply is in the chat', p, 'ended while away', lambda: holds(rig.chat(id), word))
            table.check(what + ': the row is idle', p, 'ended while away', lambda: (row.get('mode') == 'input', row.get('mode')))
            table.check(what + ': the row says it finished', p, 'ended while away', lambda: ((row.get('last_turn') or {}).get('outcome') == 'finished' and row['last_turn']['at'] >= began, 'last_turn %s, mode %s' % (row.get('last_turn'), row.get('mode'))))
            table.check(what + ': get_conversation lastMessage', p, 'ended while away', lambda: holds(rig.mcp_call('get_conversation', {'sessionId': id, 'lastMessage': True}), word))
        rig.end(first); rig.end(other)
    table.save(rig)


if __name__ == '__main__':
    try: main()
    finally: rig.close()
