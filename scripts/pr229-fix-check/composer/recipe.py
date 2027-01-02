#!/usr/bin/env python3
"""The way to empty it that we advise: 3 writes of 20 Ctrl+U, 20 ms apart, 50 ms, then the message. After an interrupt before the first word, messages of every size; narrow or wide."""
from term import *
cols = int(sys.argv[1]); t = T('recipe-%d' % cols, cols=cols); good = all_ = 0
def clear():
    for _ in range(3): os.write(t.fd, b'\x15' * 20); time.sleep(.02)
    time.sleep(.05)
try:
    for lap in range(2):
        for text in ['one', 'x\ny', 'a\nb\nc\nd\ne\nf', 'word ' * 60, 'word ' * 150, '\n'.join('l%d' % i for i in range(12)), '\n'.join('line %d' % i for i in range(200)), '/looks like a command', 'ümläut 你好 🙂']:
            t.send('SAY said-old\nWAIT 9\n' + text); t.wait(lambda: t.status() == 'busy', 8); time.sleep(.8); n = len(t.asked()); t.key('esc', gap=0); time.sleep(.05); t.wait(lambda: t.status() == 'idle', 5); clear()
            all_ += 1; word = 'marker-%d' % all_; os.write(t.fd, PASTE('SAY ' + word) + b'\r'); t.wait(lambda: any(word in a for a in t.asked()[n:]), 8); got = [a for a in t.asked()[n:] if word in a]; ok = got and 'said-old' not in got[0] and got[0].endswith('SAY ' + word); good += bool(ok)
            if not ok: print('   WRONG after %r: %r, composer %s' % (text[:20], [g[-100:] for g in got], t.composer()[:3]), flush=True); t.key('ctrl-u', 'ctrl-u', 'ctrl-u', 'enter')
            t.wait(lambda: t.status() == 'idle', 12); time.sleep(.5)
    # In a working turn it stops nothing.
    t.send('SAY said-work\nWAIT 6'); t.wait(lambda: t.status() == 'busy', 8); clear(); clear(); t.wait(lambda: t.status() == 'idle', 15); time.sleep(.5); print('   in a working turn: answer came %s' % any('● said-work' in l for l in t.lines()))
    print('== %d columns: %d of %d' % (cols, good, all_))
finally: t.close()
