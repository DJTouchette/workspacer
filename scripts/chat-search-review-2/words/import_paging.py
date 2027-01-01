"""Paging at 100, 30 and 7 a page while 600 earlier chats are being imported: nothing twice, nothing that an earlier round had lost, and what is missing is said.  import_paging.py claude|codex"""
from search_life_lib import *
import sqlite3, random
p = sys.argv[1]; N = 600; rig = Rig('imp-' + p); al = 'bcdfghjklm'
W = lambda n: 'kw' + ''.join(al[int(d)] for d in '%03d' % n)
try:
    rig.start(); i = rig.launch(p, 'qqmark\nSAY rrmark said'); rig.has(i, 'rrmark said'); rig.settled(i); rig.end(i, 10); rig.stop()
    f = [f for f in glob.glob(rig.home + ('/.claude/projects/**/*.jsonl' if p == 'claude' else '/.codex/sessions/**/*.jsonl'), recursive=True) if 'qqmark' in open(f).read()][0]; text = open(f).read()
    thread = i if p == 'claude' else re.search(r'[0-9a-f]{8}-[0-9a-f-]{27}$', f[:-6]).group(0)
    db = sqlite3.connect(rig.root + '/data/state.db'); db.row_factory = sqlite3.Row; row = dict(db.execute('select * from sessions where id=?', (i,)).fetchone()); print('   ', {k: row[k] for k in ('transcript_path', 'transcript_copy')})
    all = []
    for n in range(N):
        id = str(uuid.uuid4()); t2 = id if p == 'claude' else str(uuid.uuid4()); g = f.replace(thread, t2)
        open(g, 'w').write(text.replace(thread, t2).replace('qqmark', 'ask' + W(n)).replace('rrmark', W(n)))
        r = dict(row, id=id, transcript_path=g, transcript_copy=None, last_event_at=row['last_event_at'] - 60 * n - 60, created_at=row['created_at'] - 60 * n - 60, first_prompt='x')
        db.execute('insert into sessions (%s) values (%s)' % (','.join(r), ','.join('?' * len(r))), list(r.values())); all.append((id, W(n)))
    db.commit(); db.close()
    for x in glob.glob(rig.root + '/data/chats.db*'): os.remove(x)
    rig.start(); had = set(); silent = lost = twice = 0; L = [100, 30, 7]; k = 0; t = time.time()
    while time.time() - t < 150:
        limit = L[k % 3]; k += 1; got, cur, inc, n = [], None, None, 0
        while True:
            r = rig.http('GET', '/search?q=said&limit=%d%s' % (limit, '&cursor=' + cur if cur else ''))[1]; n += 1
            got += [(h['session_id'], h['item']) for h in r['results']]; inc = inc or r.get('incomplete'); cur = r.get('next')
            if not cur: break
        have = {s for s, _ in got} & {i for i, _ in all}; twice += len(got) - len(set(got)); gone = had - have; lost += len(gone); miss = N - len(have)
        if miss and not inc: silent += 1
        print('   %3.0f s limit %-3d pages %-3d chats %d of %d, twice %d, had before and now not %d, incomplete %s' % (time.time() - t, limit, n, len(have), N, len(got) - len(set(got)), len(gone), inc), flush=True); had |= have
        if not miss and not inc and k > 5: break
    print('TOTAL silent', silent, 'lost', lost, 'twice', twice)
finally: over(rig)
