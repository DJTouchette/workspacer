#!/usr/bin/env python3
"""What is left of R3. A Claude that was cleared under an older version runs through the
update and is cleared again on the new one: say 1, [old] /clear, say 2, [new] /clear, say 3,
stop, resume. Right: the resumed agent knows 3, and an import into an empty chats.db has all
that was said since the update.   r3_resume.py <c27|d86> <stream|pty>"""
from clib_here import *
old, t = sys.argv[1:3]; NEWBIN = rig_module.BIN; rig = CRig('r3-resume-%s-%s-%s' % (old, t, BUILD))
try:
    rig_module.BIN = '/home/user/rev/bin/' + old; rig.start(); s = S(rig, 'aa', t).begin(); s.clear(); s.turn(check=False)
    rig.kill(); rig_module.BIN = NEWBIN; rig.start(); time.sleep(3); rig.settled(s.id); s.clear(); s.turn(); print('row', {k: re.sub(r'[^"]*/', '', str(v)) for k, v in rig.rowdb(s.id).items()})
    say_('said-aa-03x' in s.words(), 'the chat has what was said since the update', s.words()); s.end(); s.resume(); print('chat ', s.words(), '\nfiles', {k[:8]: v for k, v in rig.files().items()})
    s.end(); rig.stop(); rig.drop_chats(); rig.start(); until(lambda: 'said-aa-03x' in s.words(), 10); say_('said-aa-03x' in s.words(), 'so does an import into an empty chats.db', s.words())
finally: done(rig)
