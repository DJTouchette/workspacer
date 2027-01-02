#!/usr/bin/env python3
"""What each key does to the composer: with one line, several lines, a cursor in the middle, a pasted block, nothing; at the prompt or in a turn.   keys.py idle|busy [key+key ...]"""
from term import *
mode = sys.argv[1]; tries = sys.argv[2:] or ['ctrl-u', 'ctrl-k', 'ctrl-c', 'esc', 'esc+esc', 'ctrl-a+ctrl-k', 'ctrl-s', 'ctrl-l']
BLOCK = '\n'.join('pasted line %d of a big block' % i for i in range(30))
fills = {'one line': lambda t: t.key('hello there'), 'three lines': lambda t: t.paste('line a\nline b\nline c'), 'long wrapped': lambda t: t.paste('word ' * 60), 'block': lambda t: t.paste(BLOCK), 'cursor in the middle': lambda t: (t.paste('line a\nline b\nline c'), t.key('up')), 'empty': lambda t: None}
for combo in tries:
    for name, fill in fills.items():
        t = T('%s-%s-%s' % (mode, combo, name.replace(' ', '_')))
        try:
            t.turn(); n = len(t.asked())
            if mode == 'busy': t.send('SAY said-work\nWAIT 12'); t.wait(lambda: t.status() == 'busy', 5); time.sleep(1.5)
            fill(t); before = t.composer(); t.key(*combo.split('+')); time.sleep(.7); after, foot, status = t.composer(), t.foot()[:2], t.status()
            # A second time: some keys want it twice.
            alive = True
            try: os.kill(t.pid, 0); alive = os.waitpid(t.pid, os.WNOHANG)[0] == 0
            except OSError: alive = False
            print('%s | %-14s | %-20s | %s -> %s | %s %s %s' % (mode, combo, name, [l[:30] for l in before][:4], [l[:60] for l in after][:4], status, foot, '' if alive else 'CLAUDE IS GONE'), flush=True)
            if alive and mode == 'busy': t.wait(lambda: t.status() == 'idle', 20); time.sleep(.5); print('      the turn ended with its answer: %s' % any('said-work' in l and 'SAY' not in l for l in t.lines()))
            if alive:
                t.paste('SAY marker'); t.key('enter'); t.wait(lambda: any('marker' in a for a in t.asked()), 8); print('      then the model gets: %r' % ([a[-90:] for a in t.asked()[n:]][-1:]), flush=True)
        finally: t.close()
