#!/usr/bin/env python3
"""A terminal: a turn, /clear, a turn, /branch, and nothing said in the branch; the session ends. Then chats.db is lost
(or the chat was never saved: `old`, where all of it is done on c27 and the build under test comes after). Is the
import in order?   clear_branch.py [old]"""
from clib_here import *
NEWBIN = rig_module.BIN; rig = CRig('clearbranch-%s-%s' % ('old' in sys.argv, BUILD))
try:
    if 'old' in sys.argv: rig_module.BIN = '/home/user/rev/bin/c27'
    rig.start(); s = S(rig, 'aa', 'pty').begin(); s.turn(); s.clear(); s.turn(check=False); time.sleep(1); was = set(rig.files()); rig.say(s.id, '/branch'); until(lambda: set(rig.files()) - was, 10); time.sleep(1.5); print('chat then', s.words())
    s.end(); time.sleep(1); rig.stop(); rig_module.BIN = NEWBIN; 'old' in sys.argv or rig.drop_chats(); rig.start(); s.right('imported'); print('files', {k[:4]: v for k, v in rig.files().items()}, {k: re.sub(r'[^"]*/', '', str(v)) for k, v in rig.rowdb(s.id).items()})
    s.mem = [None]; s.resume(); s.right('resumed'); rig.restart(); s.right('and restarted')
finally: done(rig)
