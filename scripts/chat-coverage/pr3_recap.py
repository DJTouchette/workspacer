#!/usr/bin/env python3
"""Juno's running recap is written after each five of the user's messages, over a
killed engine too. Prints the count she keeps.   pr3_recap.py claude|codex [no-kill]"""
from juno_common import *

provider = sys.argv[1]
rig = JunoRig('pr3-recap-' + provider, config=config())
check = Checks('recap-' + provider)


def cursor():
    try: m = json.load(open(rig.root + '/data/lookout-memory.json'))
    except (OSError, ValueError): return {}, 0
    return m.get('cursor'), len(m.get('recaps', []))


def main():
    rig.start(); juno = Juno(rig, provider=provider); rig.settled(juno.id); seen = []
    for n in range(1, 18):
        if n == 8 and 'no-kill' not in sys.argv: rig.kill(); rig.start(); rig.settled(juno.id); time.sleep(2)
        rig.say(juno.id, 'question-%d-mango\nSLOW 1\nSAY answer-%d-kiwi' % (n, n)); rig.has(juno.id, 'answer-%d-kiwi' % n); rig.settled(juno.id); time.sleep(3)
        seen.append((n, *cursor()))
    for row in seen: check.note('turns', 'after %d' % row[0], row[1:])
    check('turns', 'a recap after 5, 10 and 15', lambda: ([r[2] for r in seen] == [n // 5 for n in range(1, 18)], [r[2] for r in seen]))


if __name__ == '__main__':
    try: main()
    finally: check.done(rig.root + '/juno.json'); rig.close()
