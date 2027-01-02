#!/usr/bin/env python3
"""Does Claude draw anything when Ctrl+U took text, and nothing when there was none? How long after? Also when it was stalled, and the message goes only behind that drawing."""
from term import *
t = T('redraw', cols=70)
def back(): t.send('SAY said-old\nWAIT 15'); t.wait(lambda: t.status() == 'busy', 8); time.sleep(.8); t.key('esc'); time.sleep(2.5)
def drawn(): a = len(t.raw); t0 = time.time(); return lambda limit: (t.wait(lambda: len(t.raw) > a, limit), round(time.time() - t0, 3), t.raw[a:a + 160])
try:
    t.turn('one'); time.sleep(3)
    d = drawn(); time.sleep(4); print('   4 s at rest: %d bytes' % len(d(0)[2]))
    d = drawn(); os.write(t.fd, b'\x15' * 20); print('   Ctrl+U when empty: %r' % (d(1),))
    for stall in (0, 0, .5, 1.5, 1.5, 3):
        back(); n = len(t.asked()); d = drawn()
        if stall: os.kill(t.pid, signal.SIGSTOP)
        for _ in range(3): os.write(t.fd, b'\x15' * 20); time.sleep(.02)
        if stall: threading.Timer(stall, lambda: os.kill(t.pid, signal.SIGCONT)).start()
        got = d(6); time.sleep(.05); word = 'marker%d' % n; os.write(t.fd, PASTE('SAY ' + word)); time.sleep(.15); os.write(t.fd, b'\r'); t.wait(lambda: any(word in a for a in t.asked()[n:]), 8)
        print('   stalled %.1f s: drawn %s after %.3f s; the model got %r' % (stall, got[0], got[1], [a[-60:] for a in t.asked()[n:]]), flush=True); t.wait(lambda: t.status() == 'idle', 9); time.sleep(1)
finally: t.close()
