#!/usr/bin/env python3
"""Ctrl+U takes what is before the cursor, Ctrl+K what is behind it: both, wherever it stands. Against Down x20, Ctrl+E, Ctrl+U. Also with a background shell at work (Down may leave the input line then).   both.py uk|down [shell]"""
from term import *
way, shell = sys.argv[1], 'shell' in sys.argv; t = T('both-%s-%s' % (way, shell), cols=70); good = n_ = 0
ONE = 'SAY said-old\nWAIT 12'; BIG = ONE + '\nc\nd\ne\nf\ng\nh\ni'; WRAP = 'WAIT 12\nSAY said-old ' + 'some words here ' * 30
def clear():
    a = len(t.raw); parts = [b'\x15' * 20] * 3 + [b'\x0b' * 20] * 3 if way == 'uk' else [b'\x1b[B' * 10] * 2 + [b'\x05'] + [b'\x15' * 20] * 3
    for c in parts: os.write(t.fd, c); time.sleep(.02)
    t.wait(lambda: len(t.raw) > a, 3); time.sleep(.1)
def message(name):
    global good, n_
    n_ += 1; n = len(t.asked()); word = 'marker-%d-' % n_; os.write(t.fd, PASTE('SAY ' + word)); time.sleep(.15); os.write(t.fd, b'\r'); t.wait(lambda: any(word in a for a in t.asked()[n:]), 9); got = [a for a in t.asked()[n:] if word in a]; ok = bool(got) and got[0].strip().endswith('SAY ' + word) and 'said-old' not in got[0]; good += ok
    if not ok: print('   WRONG %s: %r, composer %s' % (name, [g[-90:] for g in got], t.composer()[:3]), flush=True); t.key('esc'); time.sleep(1); t.key('ctrl-c'); time.sleep(2.5)
    t.wait(lambda: t.status() in ('idle', 'shell'), 15); time.sleep(.6)
try:
    t.turn('one')
    if shell: t.send('CALL Bash ' + json.dumps({'command': 'sleep 900', 'description': 'x', 'run_in_background': True}) + '\nSAY started'); time.sleep(4); t.show('a shell in the background')
    for name, moves in {'end': [], 'left': ['\x1b[D'] * 3, 'up': ['up'], 'up up': ['up', 'up'], 'up x8': ['up'] * 8, 'home': ['\x1b[H'], 'up right': ['up', '\x1b[C']}.items():
        for text in (ONE, BIG, WRAP):
            t.send(text); t.wait(lambda: t.status() == 'busy', 8); time.sleep(.8); t.key('esc'); time.sleep(.8); t.key(*moves, gap=.05); clear(); message(name + ' ' + {ONE: 'two', BIG: 'block', WRAP: 'wrap'}[text])
    clear(); message('nothing in it'); print('== %s%s: %d of %d' % (way, ' with a shell' if shell else '', good, n_))
finally: t.close()
