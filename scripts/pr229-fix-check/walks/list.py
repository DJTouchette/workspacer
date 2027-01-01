"""Lines for batch.sh: list.py <from> <to> [turns] [opts for all]: one walk a seed, the ways and options in turn."""
import sys
a, b = int(sys.argv[1]), int(sys.argv[2]); turns = (sys.argv[3:] or ['4'])[0]; more = ' '.join(sys.argv[4:])
opts = ['bg', 'bg upd', 'bg calm upd', 'bg perm', 'bg noid upd', 'bg plain', 'upd', 'bg fo', 'bg calm']
for s in range(a, b):
    t, ids, o = ('stream', 'pty')[s % 2], ('unique', 'turn', 'unique', 'same')[s // 2 % 4], opts[s % 9]
    print('w%d|cd %s && python3 walk.py %s %s %d %s %s %s' % (s, sys.path[0], t, ids, s, turns, o, more))
