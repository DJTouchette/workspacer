#!/usr/bin/env python3
"""Damage pages of chats.db (index, page map, free list), start, delete 3 chats at once, and check everything afterwards.
  damage.py ENGINE HOME [CASE ...]    HOME: indexed, from gen_cjk.py saved. CASE: table:kind:count:zero|random, more than one with +"""
from breaklib import *
CASES = ['search_index:leaf:1:zero', 'search_index:leaf:1:random', 'search_index:leaf:30:random', 'search_index:internal:1:random', 'search_index:internal:30:zero',
         'search_parts:leaf:1:random', 'search_parts::30:zero', 'search_chats::1:random', 'search_chats::1:zero', 'ptrmap::1:random', 'ptrmap::30:zero', 'freelist::1:random', 'freelist::1:zero']
def tried(path):
    try: return unused(path)
    except struct.error: return dict(dirty=1, orphans=0, note='a damaged page is still in the file')
def main():
    engine, base, *cases = sys.argv[1:]
    for no, case in enumerate(cases or CASES):
        parts = [x.split(':') for x in case.split('+')]; name = parts[0][0]; rng = random.Random(no)
        home = os.path.abspath(base) + '-dmg%d' % os.getpid(); env = copy(base, home)
        if name == 'freelist':      # there must be one: delete a chat with sqlite, and no incremental_vacuum
            c = sqlite3.connect(home + '/data/chats.db'); c.execute('PRAGMA secure_delete=ON')
            for s in (sid_of(home, 0), sid_of(home, 1)):
                c.execute('DELETE FROM items WHERE chat IN (SELECT rowid FROM chats WHERE session_id=?)', (s,)); c.execute('DELETE FROM chats WHERE session_id=?', (s,))
            c.commit(); c.execute('PRAGMA wal_checkpoint(TRUNCATE)'); c.close()
        before = digest(home); got = [p for x in parts for p in damage(home, x[0], x[1] or None, int(x[2]), x[3], rng)]
        ns = [int(re.match(r'\{"text":"needle(\d+)', b)[1]) for b, in db(home).execute("SELECT body FROM items WHERE id=1 AND body LIKE '{\"text\":\"needle%'") if int(re.match(r'\{"text":"needle(\d+)', b)[1]) < 100000]
        gone = {2, 3, 5}; sids = [sid_of(home, n) for n in gone]
        e = Engine(engine, home, env); t = time.time(); io0 = e.written()
        first = found(e, 'needle50')
        replies = [e.get('/sessions/%s/forget' % s, {}) for s in sids]
        done = settled(home, 100); time.sleep(2.5); io = e.written() - io0; time.sleep(12)
        now = needles(e, ns, gone); more = e.written() - io0 - io; cpu = e.cpu(); time.sleep(2); idle = round(e.cpu() - cpu, 2)
        kept = same({k: v for k, v in before.items() if k[0] not in sids}, {k: v for k, v in digest(home).items() if k[0] not in sids})
        said = collections.Counter(str(e.search('needle%d' % n)[2])[:160] for n in now['missed'][:20]).most_common(2); left = scan(home, {('chat', g) for g in gone}); health = e.raw('/health')[1].get('x-workspacer-chats')
        back = [s for s in sids if db(home).execute('SELECT 1 FROM chats WHERE session_id=?', (s,)).fetchone()]
        tabs = db(home).execute("SELECT name FROM sqlite_master WHERE name LIKE 'search%'").fetchall(); e.stop(); z = tried(home + '/data/chats.db')
        say(case=case, pages=got[:5], problem=e.problem, first=(first['hits'], first['incomplete']), delete=[(r[0], (r[1] or {}).get('chat_left') if isinstance(r[1], dict) else r[1]) for r in replies], settled_s=done, written_mb=io // 1_000_000,
            written_idle_mb=round(more / 1e6, 1), cpu=(cpu, idle), **now, misses_say=said, kept=kept, back=back, left=left or 'clean', health=health, integrity=integrity(home), refs=refs(home), unused=z if z['dirty'] or z['orphans'] else 'all 0', log=logged(home, 4), times=len(logged(home, 9999)), tables=len(tabs))
        shutil.rmtree(home)
main()
