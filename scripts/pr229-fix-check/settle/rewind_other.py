#!/usr/bin/env python3
"""A Claude terminal: two turns, /clear, a turn in the new conversation, /resume back to the first one, and there the
second message is taken back (/rewind) and another said. What was said in the other conversation was not taken back:
is it in the chat still?   rewind_other.py [control]   `control`: without going to the other conversation."""
import sys; sys.path.insert(0, '/home/user/rev/clara')
import rewinds_lib as L
from clib import *
control = 'control' in sys.argv; rig = CRig('settle-rewind-%s-%s' % (control, BUILD)); L.rig = rig
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); s.turn(); first, m1, two = s.file(), list(s.mem), s.chat[-2:]; s.right('two turns')
    if not control:
        s.clear(); s.turn(); s.right('a turn after the /clear'); was = s.file()
        rig.say(s.id, '/resume ' + first); until(lambda: s.file() != was, 15); time.sleep(2); rig.settled(s.id); s.mem = m1
    chat = list(s.chat); L.rewind(s); s.chat = [w for w in chat if w not in two]
    s.turn(); s.right('went back to before the second message'); s.turn(); s.right('a turn more'); s.end(); time.sleep(1); s.right('stopped')
    print('files', rig.files()); had = s.words()
    rig.stop(); rig.drop_chats(); rig.start(); time.sleep(1); s.words(); time.sleep(2); print('chat  ', had); print('import', s.words())
finally: done(rig)
