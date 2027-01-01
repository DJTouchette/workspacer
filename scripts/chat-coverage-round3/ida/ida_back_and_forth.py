#!/usr/bin/env python3
"""One Claude terminal: /clear, back to the first conversation (/resume <id>),
and /clear again, all on one version. Every word has to reach the chat.
   ida_back_and_forth.py [times]"""
from ida_lib import *
import re
rig = IdaRig('ida-backforth'); rig_module.BIN = os.environ.get('COV_BIN', NEW)
def words(id): return [m for k, t in rig.chat(id) if k == 'assistant_text' for m in re.findall(r'w-\w+-', str(t))]
def say(w): rig.say(id, 'q%s\nSAY %s' % (w, w)); ok = rig.has(id, w, 20); rig.settled(id); print('   %s: %s' % (w, 'shown' if ok else 'NOT SHOWN')); all_.append(w)
def paths(): r = rig.one('select transcript_path, earlier_transcripts from sessions where id=?', id, db='state')[0] if rig_module.BIN == NEW else (0, 0); return [os.path.basename(p)[:4] for p in json.loads(r[1] or '[]') + [r[0] or '']]
try:
    rig.start(); id = rig.launch('claude', 'qw-1-\nSAY w-1-', transport='pty'); rig.has(id, 'w-1-'); rig.settled(id); all_ = ['w-1-']
    for n in range(int((sys.argv + ['1'])[1])):
        rig.say(id, '/clear'); time.sleep(3); say('w-b%d-' % n); rig.say(id, '/resume ' + id); time.sleep(4); say('w-c%d-' % n); print('  ', paths())
    rig.say(id, '/clear'); time.sleep(3); say('w-d-'); say('w-e-'); print('  ', paths())
    check(words(id) == all_, 'while it runs', words(id)); rig.end(id); time.sleep(2); check(words(id) == all_, 'once it is stopped', words(id)); rig.restart(hard=False); time.sleep(12); check(words(id) == all_, 'after a restart', words(id)); rig.import_all(); time.sleep(1); check(words(id) == all_, 'after an import', words(id))
finally: rig.close(); report('back and forth')
