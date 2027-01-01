"""Lines for batch.sh: list.py <from> <to> [turns]: one walk a seed, the ways and options in turn."""
import sys
a, b = int(sys.argv[1]), int(sys.argv[2]); turns = (sys.argv[3:] or ['4'])[0]
opts = ['calm', '', 'perm', 'calm noid', 'plain', 'fo', '']
for s in range(a, b):
    t, ids, o = ('stream', 'pty')[s % 2], ('unique', 'turn', 'same')[s // 2 % 3], opts[s % 7]
    print('w%d|cd %s && python3 walk.py %s %s %d %s %s' % (s, sys.path[0], t, ids, s, turns, o))
