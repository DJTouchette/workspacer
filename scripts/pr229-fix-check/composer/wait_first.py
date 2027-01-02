#!/usr/bin/env python3
"""Clearing that also holds when Claude stands still: one write of Ctrl+E and 20 Ctrl+U (so that it draws wherever the cursor is), wait until it has drawn, only then the rest.   wait_first.py [kinds]"""
from term import *
t = T('wait-' + '-'.join(sys.argv[1:]), cols=70); good = n_ = 0; took = []
ONE = 'SAY said-old\nWAIT 12'; BIG = ONE + '\nc\nd\ne\nf\ng\nh\ni'; WRAP = 'WAIT 12\nSAY said-old ' + 'some words here ' * 30
def drawn(a, limit=5): return t.wait(lambda: len(t.raw) > a, limit)
def clear():
    a = len(t.raw); os.write(t.fd, b'\x05' + b'\x15' * 20); ok = drawn(a)
    for c in [b'\x15' * 20] * 2 + [b'\x0b' * 20] * 3: time.sleep(.03); os.write(t.fd, c)
    time.sleep(.12); return ok
if sys.argv[1:] == ['k']:    # how many Ctrl+K read at once are line breaks?
    t.turn('one')
    for c, name in ((b'\x0b' * 1, '1 K'), (b'\x0b' * 20, '20 K'), (b'\x0b' * 40, '40 K'), (b'\x0b' * 60, '60 K'), (b'\x15' * 20 + b'\x0b' * 20, '20 U 20 K'), (b'\x15' * 60 + b'\x0b' * 60, '60 U 60 K'), (b'\x15' * 60, '60 U'), (b'\x15' * 120, '120 U')):
        t.paste('ab\ncd'); t.key('\x1b[H'); os.kill(t.pid, signal.SIGSTOP); time.sleep(.2); os.write(t.fd, c); time.sleep(.2); os.kill(t.pid, signal.SIGCONT); time.sleep(.8); print('   %-10s read at once: %d rows, %s' % (name, len(t.composer()), t.composer()[:3]), flush=True); t.key('ctrl-c'); time.sleep(2.2)
    t.close(); sys.exit()
try:
    t.turn('one')
    for stall in (0, 0, .5, 3):
        for name, moves in {'end': [], 'home': ['\x1b[H'], 'left': ['\x1b[D'] * 3, 'up': ['up']}.items():
            for text in (ONE, BIG, WRAP):
                t.send(text); t.wait(lambda: t.status() == 'busy', 8); time.sleep(.8); t.key('esc'); time.sleep(.8); t.key(*moves, gap=.05); time.sleep(.3)
                if stall: os.kill(t.pid, signal.SIGSTOP); threading.Timer(stall, lambda: os.kill(t.pid, signal.SIGCONT)).start()
                t0 = time.time(); ok = clear(); took.append(round(time.time() - t0 - stall, 2)); n_ += 1; n = len(t.asked()); word = 'marker-%d-' % n_; os.write(t.fd, PASTE('SAY ' + word)); time.sleep(.15); os.write(t.fd, b'\r'); t.wait(lambda: any(word in a for a in t.asked()[n:]), 9); got = [a for a in t.asked()[n:] if word in a]
                right = bool(got) and got[0].endswith('SAY ' + word) and 'said-old' not in got[0] and '\n\n\n' not in got[0]; good += right
                if not right: print('   WRONG stall %.1f %s %s, drawn %s: %r %s' % (stall, name, {ONE: 'two', BIG: 'block', WRAP: 'wrap'}[text], ok, [g[-90:] for g in got], t.composer()[:3]), flush=True); t.key('ctrl-c'); time.sleep(2.5)
                t.wait(lambda: t.status() == 'idle', 15); time.sleep(.5)
    print('== %d of %d; took beyond the stall %.2f to %.2f s' % (good, n_, min(took), max(took)))
finally: t.close()
