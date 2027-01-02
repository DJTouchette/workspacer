#!/usr/bin/env python3
"""Put-back text, the cursor moved by arrows, then: which key first, so that Ctrl+U takes all?   cursor.py keys | stalled"""
from term import *
ONE = 'SAY said-old\nWAIT 15'; BIG = 'SAY said-old\nWAIT 15\nc\nd\ne\nf'; WRAP = 'WAIT 15\nSAY said-old ' + 'some words here ' * 30
t = T('cursor-' + sys.argv[1], cols=70)
def back(text): t.send(text); t.wait(lambda: t.status() == 'busy', 8); time.sleep(.8); t.key('esc'); time.sleep(.8)
def ctrl_u(): [(os.write(t.fd, b'\x15' * 20), time.sleep(.02)) for _ in range(3)]; time.sleep(.3)
try:
    t.turn('one')
    if sys.argv[1] == 'keys':
        FIRST = {'nothing': b'', 'ctrl-e': b'\x05', 'down x20': b'\x1b[B' * 20, 'down x20, ctrl-e': b'\x1b[B' * 20 + b'\x05', 'ctrl-end': b'\x1b[1;5F', 'end': b'\x1b[F'}
        for name, moves in {'left': ['\x1b[D'] * 3, 'up': ['up'], 'up up': ['up', 'up'], 'up x8': ['up'] * 8, 'home': ['\x1b[H']}.items():
            for text in (ONE, BIG, WRAP):
                for first, b in FIRST.items():
                    back(text); t.key(*moves, gap=.05); mid = t.composer()
                    for i in range(0, len(b), 15): os.write(t.fd, b[i:i + 15]); time.sleep(.03)
                    ctrl_u(); left = t.composer(); print('   %-6s %-5s first %-16s: %s' % (name, {ONE: 'two', BIG: 'six', WRAP: 'wrap'}[text], first, 'empty' if left == ['❯'] else 'LEFT %s' % [l[:30] for l in left][:3]), flush=True)
                    t.key('ctrl-c'); time.sleep(2.2)
                    if t.composer() != ['❯']: t.key('ctrl-c'); time.sleep(2.2)
    else:
        for text, how in ((ONE, '3x20'), (BIG, '3x20'), (ONE, '3x20 + message'), (ONE, '60 single'), (ONE, 'ctrl-e between'), (ONE, 'other keys between'), (ONE, '3x15'), (ONE, '2x20')):
            for lap in range(3):
                back(text); n = len(t.asked()); os.kill(t.pid, signal.SIGSTOP); time.sleep(.2)
                chunks = {'3x20': [b'\x15' * 20] * 3, '3x20 + message': [b'\x15' * 20] * 3 + [PASTE('SAY marker%d' % lap)], '60 single': [b'\x15'] * 60, 'ctrl-e between': [b'\x15' * 20, b'\x05'] * 3, 'other keys between': [b'\x15' * 20, b'\x1b[F'] * 3, '3x15': [b'\x15' * 15] * 3, '2x20': [b'\x15' * 20] * 2}[how]
                for c in chunks: os.write(t.fd, c); time.sleep(.02)
                time.sleep(.5); os.kill(t.pid, signal.SIGCONT); time.sleep(1); print('   stalled, %-20s: %s' % (how, [l[:40] for l in t.composer()][:3]), flush=True); t.key('ctrl-c'); time.sleep(2.2)
finally: t.close()
