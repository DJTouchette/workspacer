#!/usr/bin/env python3
"""A terminal: two turns on the version under test, then an older one takes over while it runs; there the second message is
taken back, another said, and /branch typed (or not); then the version under test again. Are the words that were taken
back gone?   old_rewind.py c27|d86 [nobranch] [more]   more: a turn in the branch, too"""
from clib_here import *
import rewinds_lib as L
old = sys.argv[1]; NEWBIN = rig_module.BIN; rig = CRig('oldrewind-%s-%s' % ('-'.join(sys.argv[1:]), BUILD)); L.rig = rig
def swap(b): rig.kill(); rig_module.BIN = b; rig.start(); time.sleep(3); rig.settled(s.id)
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); s.turn(); s.right('two turns'); time.sleep(1); swap('/home/user/rev/bin/' + old)
    L.rewind(s); s.turn(); print('on the old one', s.words())
    if 'nobranch' not in sys.argv: was = set(rig.files()); rig.say(s.id, '/branch'); print('branched', bool(until(lambda: set(rig.files()) - was, 10))); time.sleep(1.5)
    if 'more' in sys.argv: s.turn()
    swap(NEWBIN); s.right('on the new one again'); print('files', {k[:4]: v for k, v in rig.files().items()}, {k: re.sub(r'[^"]*/', '', str(v)) for k, v in rig.rowdb(s.id).items()})
    s.turn(); s.right('a turn on'); s.end(); s.right('stopped'); s.resume(); s.right('resumed'); s.end(); rig.stop(); rig.drop_chats(); rig.start(); s.right('imported')
finally: done(rig)
