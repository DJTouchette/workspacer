"""Find in a chat (/sessions/:id/find) against search and the second opinion: the same messages for random ASCII and other queries, with
control characters, quotes with spaces, digits.   findeq.py [seed]"""
import sys, random, sqlite3, glob, urllib.parse
from rig import *; import search_oracle as o, oracle2; oracle2.patch_all()
seed = int(sys.argv[1]) if len(sys.argv) > 1 else 1; R = random.Random(seed); rig = Rig('findeq%d' % seed)
ASCII = ['a', 'B', 'ab', 'Abc', '1', '12', '2', '-', '--', ' ', '  ', '\n', '\t', '\r\n', '\0', '\x1c', '\x1f', '\x0b', '\x0c', '\x7f', '"', "'", '#', '#1', '.', '0.0', 'x_y', '/', '\\n', '<u8>']
OTHER = ['é', 'e\u0301', 'ß', 'İ', '猫', '🎉', '\u2011', '\u00ad', '\u00a0', '“', '\u2003', 'ﬁ', 'Σ', '\u200b']
def text(n, bits): return ''.join(R.choice(bits) for _ in range(R.randint(1, n)))
try:
    rig.start(); s0 = rig.launch('acp', 'SAY first'); rig.has(s0, 'first', 40); time.sleep(1); rig.stop(); path = glob.glob(rig.root + '/data/*chats.db')[0]; db = sqlite3.connect(path); now = int(time.time() * 1000) - 86400000; ids = []
    for c in range(40):
        id = str(uuid.uuid4()); ids.append(id); row = db.execute('INSERT INTO chats (session_id, provider, cwd, seq, revision, created_at, updated_at) VALUES (?,?,?,?,?,?,?)', (id, 'claude', rig.project, 3, 1, now, now)).lastrowid
        for k in range(1, 4): db.execute('INSERT INTO items (chat, id, seq, kind, at, body) VALUES (?,?,?,?,?,?)', (row, k, k, 'user_message' if k % 2 else 'assistant_text', None, json.dumps({'text': text(14, ASCII if c % 3 else ASCII + OTHER) + 'z'})))
    db.commit(); db.close(); rig.start(); o.until_indexed(rig, 40); known = o.chats(rig, ids); n = diff = wrong = found = 0
    while n < 400:
        t = R.choice([x for c in known.values() for x in c.values()]); at = R.randrange(len(t)); q = t[at:at + R.choice((1, 2, 3, 5, 9))] if R.random() < .7 else text(3, ASCII); q = '"%s"' % q.replace('"', '') if R.random() < .4 else q
        q = q.strip()
        if not oracle2.enough(oracle2.words(q)): continue
        n += 1; u = urllib.parse.quote(q, safe=''); hits = o.pages(rig, q, 100)[0]; ws = oracle2.words(q)
        for id in R.sample(ids, 8):
            f = {m['item'] for m in rig.http('GET', '/sessions/%s/find?q=%s' % (id, u))[1]['matches']}; s = {h['item'] for h in hits if h['session_id'] == id}; w = {k for k, x in known[id].items() if oracle2.matches(ws, oracle2.fold(x))}; found += bool(s)
            if f != s: diff += 1; print('FIND %s SEARCH %s ORACLE %s %r in %r' % (sorted(f), sorted(s), sorted(w), q, {k: known[id][k] for k in f ^ s}), flush=True)
            elif s != w: wrong += 1; print('BOTH %s ORACLE %s %r in %r' % (sorted(s), sorted(w), q, {k: known[id].get(k) for k in s ^ w}), flush=True)
    print(n, 'queries, 8 chats each:', found, 'with matches; find differs from search', diff, '; both differ from the oracle', wrong)
finally: rig.close()
