#!/usr/bin/env python3
"""Claude in a terminal, interrupted in an answer: does the row get to its
prompt again, and does the next message reach it?   pr3_pty_interrupt.py"""
from apps_lib import *
rig = Rig('pr3-ptyint-' + os.path.basename(BIN)); up(rig)
try:
    id = rig.launch('claude', 'question-1-mango\nSAY answer-1-kiwi', transport='pty'); rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    rig.say(id, 'question-7-mango\nSLOW 30\nSAY ' + ' '.join('zz%02d' % i for i in range(40))); time.sleep(6)
    print(rig.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'})); ok = rig.settled(id, 30)
    check('claude pty', 'running', 'at its prompt after an interrupt', ok, rig.row(id).get('mode'))
    print(rig.say(id, 'question-9-mango\nSAY answer-9-kiwi')); check('claude pty', 'running', 'the next message is answered', rig.has(id, 'answer-9-kiwi', 40), rig.chat(id)[-4:])
    print(rig.row(id).get('mode'), [(k, str(t)[:80]) for k, t in rig.chat(id)])
finally: rig.close()
