"""First import of 600 earlier chats, killed four times on the way: whatever a search does not find, it says it is not done.  search_life_bulk.py claude|codex"""
from search_life_lib import *
import sqlite3, random
p = sys.argv[1]; N = 600; rig = Rig('bulk-' + p); al = 'bcdfghjklm'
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
    rnd = random.Random(3); silent = miss = asked = 0
    def probe(k):
        global silent, miss, asked
        for id, w in rnd.sample(all, k):
            hits, inc = find(rig, w); asked += 1
            if not any(h['session_id'] == id for h in hits):
                miss += 1
                if not inc: silent += 1; BAD.append('silent miss %s' % w); print('FAIL silent miss', w, flush=True)
    for k in range(4):
        rig.start(); time.sleep([0, 10.3, 11, 12][k]); probe(15); rig.kill(); c = sqlite3.connect(rig.root + '/data/chats.db'); print('   killed with', c.execute('select count(*) from chats').fetchone(), 'chats', miss, 'missed', flush=True); c.close()
    rig.start(); t = time.time()
    while time.time() - t < 60: 
        probe(4)
        if find(rig, 'zzqq')[1] is None: break
        time.sleep(1)
    print('   done after %.0f s; %d asked, %d missed, %d silently' % (time.time() - t, asked, miss, silent)); miss = 0; probe(600); print('   at the end missed', miss, 'of 600')
    hits, inc = o.pages(rig, 'said'); print('   paged: sessions', len({h['session_id'] for h in hits}), 'of', N, 'twice', len(hits) - len({(h['session_id'], h['item']) for h in hits}))
finally: over(rig)
