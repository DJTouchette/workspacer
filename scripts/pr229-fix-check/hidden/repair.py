#!/usr/bin/env python3
"""A chats.db in which a session's chat has an empty provider, as e8 could leave it: is it shown again?   H_NEXT=e9|m2 repair.py <how>
e8 | e8-norow      the copy e8 left of first-later (first_said.py), with its History row, without (norow: a delete, which state.db notes), or with no state.db at all (nostate)
empty | empty-norow | null   f2's session ta, 10 words, its provider made '' or NULL
unknown | unknown-norow     its provider one this version does not know: to be left alone, not changed and not shown"""
from keep import *
import marks
how = sys.argv[1]; b = NEXT
if how.startswith('e8'):
    f = restore('first-later', 'c27', STORE + '/first-later-c27.tgz'); rig = f.rig; t = next(s for s in f.ss if s.label == 'T'); old = ['ask-tt-92x']; shutil.rmtree(rig.root + '/data'); shutil.copytree('/home/user/rev/logs/hidden/said-e8-4-noimport', rig.root + '/data', symlinks=True)
else: f = marks.load('f2'); rig = f.rig; t = next(s for s in f.ss if s.label == 'ta'); old = list(t.chat)
def row(): return [dict(r) for r in chats(rig, "select provider, cwd is not null cwd, seq, revision, (select count(*) from items i where i.chat=c.rowid) items from chats c where session_id=? and agent_id=''", t.id)]
def look(when):
    got = [w for k, x in texts(rig, t.id) for w in words(k, x)]; rest = [(s.label, [w for w in s.chat if w not in {w for k, x in texts(rig, s.id) for w in words(k, x)}]) for s in f.ss if s.id != t.id]; print('  %-16s words %d of %d, twice %s, listed %s, saved %s, others lack %s' % (when, len([w for w in old if w in got]), len(old), sorted({w for w in got if got.count(w) > 1}), t.id in lists_of(rig), row(), [x for x in rest if x[1]]), flush=True); return [w for w in old if w in got] == old
try:
    if not how.startswith('e8'): p = {'empty': "''", 'null': 'NULL', 'unknown': "'nobody-knows'"}[how.split('-')[0]]; chats(rig, 'update chats set provider=%s where session_id=?' % p, t.id, write=True)
    if how.endswith('nostate'): [os.remove(p) for p in glob.glob(rig.root + '/data/state.db*')]
    if how.endswith('norow'): sql(rig, 'delete from sessions where id=?', t.id, write=True); sql(rig, 'delete from events where session_id=?', t.id, write=True)
    was = row(); print('  before', was); use(b); rig.start(); time.sleep(2); a = look('a start'); import_all(rig); time.sleep(1); look('an import'); up(f); c = look('a second start')
    if how.startswith('unknown'): now = row(); say_(now == was, 'left as it was', [was, now])
    else:
        say_(a and c, 'shown again'); w = 'ask-again-01x'
        try: rig.launch('claude', w + '\nSAY said-again-01x', resume=t.id, transport='pty'); time.sleep(8); old.append(w); f.kill(t); up(f); look('gone on with')
        except Refused as e: print('  resume refused', str(e)[:160])
    rig.stop(); rig.drop_chats(); rig.start(); import_all(rig); time.sleep(2); look('empty chats.db'); panics(rig)
finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
