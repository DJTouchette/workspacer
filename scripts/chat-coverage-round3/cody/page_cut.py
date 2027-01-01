#!/usr/bin/env python3
"""/m-next left open while a turn is put together again around a call only the rollout has: the whole answer, once,
in order, without a reload.   page_cut.py [kills=4]"""
import sys
from cody_lib import *
sys.argv[1:] = ['misses', 'codex', *sys.argv[1:]]
kills = int((sys.argv[3:] or [4])[0])
import pr3_web_open as W
rig = W.rig; b = W.Browser(rig)
try:
    rig.start(); id = rig.launch('codex', W.ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id); n = W.Next(b, 'open'); n.chat(id)
    for i in range(2, 2 + kills):
        words = ['w%02d%02d' % (i, k) for k in range(40)]
        rig.say(id, 'question-%d-mango\nCALL view_image {"path": "/gone-%d.png"}\nSLOW 8\nSAY %s answer-%d-kiwi' % (i, i, ' '.join(words), i)); time.sleep(2.5 + i * .5); rig.kill(); time.sleep(0 if i % 2 else 8); rig.start(); rig.has(id, 'answer-%d-kiwi' % i, 60); rig.settled(id); time.sleep(19)
        # Each word is in the question too.
        t = n.tx().split('question-%d-mango' % i)[-1]; off = [w for w in words if t.count(w) != 2]
        check('kill %d: the open page has the answer once' % (i - 1), '' if not off else '      %d words are not there once: %s ... %s' % (len(off), off[:3], t[-300:]))
    print('%d bad' % len(bad))
finally: b.close(); rig.close()
