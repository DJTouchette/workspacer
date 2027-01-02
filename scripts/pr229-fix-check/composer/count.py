#!/usr/bin/env python3
"""How many Ctrl+U one write may hold, and how many a put-back message needs in a narrow terminal.   count.py write|narrow"""
from term import *
t = T('count-' + sys.argv[1], cols=44 if sys.argv[1] == 'narrow' else 120)
def back(text):
    t.send(text); t.wait(lambda: t.status() == 'busy', 8); time.sleep(1); t.key('esc'); time.sleep(.8)
try:
    if sys.argv[1] == 'write':
        for n in (10, 20, 30, 32, 33, 36, 40, 44, 64, 65, 100, 200):
            back('WAIT 9\nSAY said-old\nline'); os.write(t.fd, b'\x15' * n); time.sleep(.5); one = t.composer(); t.key(*['ctrl-u'] * 8, gap=.03); time.sleep(.3)
            print('   one write of %3d: %s, then 8 single ones: %s' % (n, one, t.composer()), flush=True)
        for size, gap in ((10, .02), (20, .02), (30, .005), (30, 0)):
            back('WAIT 9\nSAY said-old\nline'); [(os.write(t.fd, b'\x15' * size), time.sleep(gap)) for _ in range(5)]; time.sleep(.4); print('   5 writes of %d, %.3f s apart: %s' % (size, gap, t.composer()), flush=True)
    else:
        for size in (300, 700, 950, 1500):
            text = ('WAIT 9\nSAY said-old ' + 'some words here ' * 100)[:size]; back(text); c = t.composer(); n = 0
            while ''.join(t.composer()).strip() != '❯' and n < 90: t.key('ctrl-u', gap=.06); n += 1
            print('   %d characters, 44 columns: %d rows shown, %s..., empty after %d' % (size, len(c), c[:1], n), flush=True)
finally: t.close()
