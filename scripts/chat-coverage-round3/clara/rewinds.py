#!/usr/bin/env python3
"""In a terminal: a rewind, /compact, an interrupt and a failed turn around
/clears; then stops, kills, resumes and /resume back. Nothing that was taken
back comes again, nothing twice.   rewinds.py"""
import rewinds_lib as L
from clib import *
from rewinds_lib import rewind
rig = CRig('clara-rewinds-' + BUILD)
L.rig = rig
kinds = lambda s: [(k, re.sub(r'\s+', ' ', str(t))[:40]) for k, t in rig.chat(s.id) if k not in ('user_message', 'assistant_text')] + [(k, str(t)[:40]) for k, t in rig.chat(s.id) if 'rror' in str(t) or 'nterrupt' in str(t)]
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); s.turn(); s.turn(); print(rewind(s)[-300:]); s.turn(); s.right('after a rewind'); print(rig.files())
    first = s.file(); m1 = list(s.mem); s.clear(); s.turn(); s.turn(); rewind(s); s.turn(); s.right('a rewind after the /clear'); rig.restart(); time.sleep(1.5); s.right('killed'); s.turn()
    rewind(s, 2); s.right('two taken back (shown until the next message)') if False else None; s.turn(); s.right('two taken back'); s.end(); s.right('stopped'); s.resume(); s.right('resumed')
    rig.say(s.id, '/compact'); time.sleep(3); rig.settled(s.id); s.mem = [None]; s.turn(); s.right('compacted'); k = kinds(s); print(k); s.clear(); s.turn(); k = kinds(s); s.end(); rig.restart(); s.right('cleared, stopped, up'); say_(kinds(s) == k, 'the rest is as it was', [k, kinds(s)]); s.resume(); s.right('resumed')
    was = s.file(); rig.say(s.id, '/resume ' + first); until(lambda: s.file() != was, 10); time.sleep(2); s.mem = m1; s.turn(); s.right('/resume back to one with a rewind'); k = kinds(s); rewind(s); s.turn(); s.right('a rewind there'); s.end(); rig.restart(); s.right('stopped, up'); say_(kinds(s) == k, 'the rest is as it was', [k, kinds(s)]); s.resume(); s.right('resumed')
finally: done(rig)
