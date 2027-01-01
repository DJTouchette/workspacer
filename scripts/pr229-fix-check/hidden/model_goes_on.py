"""The stand-in model of clib's rig, started again on a kept state: its ids go on
from the answers it gave (they began at 1 again, and Claude's message ids are
never used twice)."""
import os, sys
there = '/home/user/rev/cov/scripts/chat-coverage/pr3_more_model.py'
try: gave = sum(1 for _ in open(sys.argv[2]))
except OSError: gave = 0
source = open(there).read().replace("open(at + '/fake_model.py').read()", "open(at + '/fake_model.py').read().replace('itertools.count(1)', 'itertools.count(%d)')" % (gave + 1))
__file__ = there; exec(compile(source, there, 'exec'))
