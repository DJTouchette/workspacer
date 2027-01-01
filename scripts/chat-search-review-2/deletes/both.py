#!/usr/bin/env python3
"""Pages of the chats themselves AND of the index damaged at once: nothing may get worse than the damage, no endless work.
  both.py ENGINE HOME [CASE ...]   CASE as in damage.py"""
import uuid
from breaklib import *
import hashlib
CASES = ['items:leaf:1:random+search_index:leaf:30:random', 'items:leaf:5:zero+search_index:internal:10:random', 'items:internal:1:random+search_index:leaf:30:random', 'items:overflow:5:random+search_index:leaf:30:random',
         'sqlite_autoindex_items_1:leaf:2:random+search_index:leaf:30:random', 'items_by_source:leaf:2:zero+search_index:leaf:30:random', 'chats:leaf:1:random+search_index:leaf:30:random']
def readable(home):
    """Every chat that can be read whole, by its own query: {rowid: hash}"""
    out = {}
    for row in range(1, 260):
        c = db(home)
        try:
            h = hashlib.sha256(); n = 0
            for i in c.execute('SELECT id, seq, kind, at, body, source FROM items WHERE chat=? ORDER BY id', (row,)): h.update(repr(i).encode()); n += 1
            if n: out[row] = h.hexdigest()
        except sqlite3.DatabaseError: pass
        finally: c.close()
    return out
def main():
    engine, base, *cases = sys.argv[1:]
    for no, case in enumerate(cases or CASES):
        home = os.path.abspath(base) + '-both%d' % os.getpid(); env = copy(base, home); rng = random.Random(no + 5); all_ = readable(home)
        got = [p for x in case.split('+') for p in damage(home, *(lambda a, b, c, d: (a, b or None, int(c), d))(*x.split(':')), rng)]
        before = readable(home); out = []; new = str(uuid.uuid4())
        for start in (1, 2):
            e = Engine(engine, home, env); io = []
            [e.search('needle%d' % n) for n in range(40)]
            if start == 1: bench.spawn(e, 'copilot', new, 'saidafterdamage'); sid = None
            for _ in range(3): time.sleep(8); io.append((e.written() // 1_000_000, round(e.cpu(), 1)))
            saved = db(home).execute("SELECT COUNT(*) FROM items i JOIN chats c ON c.rowid=i.chat WHERE session_id=? AND body LIKE '%saidafterdamage%'", (new,)).fetchone()[0]
            hits = [found(e, 'needle%d' % n)['hits'] for n in range(60)]; f = found(e, 'needle1')
            out.append(dict(each_8s_written_mb_cpu=io, problem=e.raw('/health')[1].get('x-workspacer-chats'), new_chat_saved=saved, found='%d of 60' % sum(h == 1 for h in hits), incomplete=f['incomplete'], olds=olds(home), anew=open(home + '/engine.log').read().count('wrote the saved chats anew'), log=sorted({l[:150] for l in logged(home, 99) if 'pass exceeded' not in l})[:5]))
            if start == 1: e.get('/sessions/%s/signal' % new, {'signal': 'SIGTERM'}); time.sleep(1)
            e.stop()
        after = readable(home)
        say(case=case, pages=got[:4], chats=len(all_), readable_when_damaged=len(before), readable_after=len(after), LOST_SINCE=sorted(before.keys() - after.keys()), CHANGED=[k for k in before if k in after and before[k] != after[k]], starts=out, integrity=str(integrity(home))[:200]); shutil.rmtree(home)
main()
