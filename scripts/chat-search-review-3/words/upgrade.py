"""An index that 46100a6b3 made (FORMAT 2), opened by r3: what searches say while it is made anew, and whether the end is the
same as head's own fresh index of the same chats.   upgrade.py [chats] [seed]"""
import sys, random, sqlite3, glob, subprocess, shutil, datetime, urllib.parse
from rig import *; import rig as rigmod, search_oracle as o, oracle2; oracle2.patch_all()
QUIET = 1
N, seed = int(sys.argv[1]) if len(sys.argv) > 1 else 1500, int(sys.argv[2]) if len(sys.argv) > 2 else 1; R = random.Random(seed); rig = Rig('upgrade%d' % seed)
iso = lambda ms: datetime.datetime.fromtimestamp(ms / 1000, datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%S.000Z')
MINE = ['the 猫 sleeps', 'party 🎉', 're\u2011run it', 'state\u2010of\u2010the\u2010art', 'soft\u00adware', 'I ❤️ it', 'zero\u200bwidth', 'plain words here', '東京都', 'end 猫']
NOT = ['[fleet] Reports from agents you started:\n- reportword\n\notherwise answer only: Noted.', '[Request interrupted by user]', 'This session is being continued from a previous conversation summaryword\n/p/s.jsonl']
THEIRS = ['[Request interrupted by user]\nlogword why', '[fleet] truckword fix it', '<system-reminder>x</system-reminder>\nreminderword?']
def fc(port):
    env = dict(rig.env()); return subprocess.Popen([S + '/bin/head/release/claudemon', 'serve', '--db-path', rig.root + '/data/state.db', '--api-port', str(rig.api), '--hook-port', str(port)], env=env, cwd=rig.root, stdout=open(rig.root + '/fc.log', 'a'), stderr=subprocess.STDOUT)
def formats():
    db = sqlite3.connect('file:%s?mode=ro' % path, uri=True); r = db.execute('SELECT format, COUNT(*) FROM search_chats GROUP BY 1').fetchall(); db.close(); return r
try:
    rig.start(); s = rig.launch('acp', 'SAY first'); rig.has(s, 'first', 40); time.sleep(1); rig.stop(); path = glob.glob(rig.root + '/data/*chats.db')[0]; now = int(time.time() * 1000)
    db = sqlite3.connect(path); ids = []
    db.execute('DELETE FROM search_chats'); db.execute('DELETE FROM search_parts'); db.execute('DELETE FROM search_index')
    for c in range(N):
        id = str(uuid.uuid4()); ids.append(id); n = R.choice([1, 3, 10, 90]); at = now - R.randrange(300 * 86400_000)
        row = db.execute('INSERT INTO chats (session_id, provider, cwd, seq, revision, created_at, updated_at) VALUES (?,?,?,?,?,?,?)', (id, 'claude', rig.project, n * 3, 1, at, at)).lastrowid
        for k in range(1, n + 1):
            user = R.random() < .4; t = R.choice(NOT) if user and R.random() < .2 else R.choice(THEIRS) + ' c%dk%d' % (c, k) if user and R.random() < .2 else ' '.join(R.choice(MINE) for _ in range(R.choice([1, 2, 30]))) + ' c%dk%d' % (c, k)
            body = {'text': t, 'timestamp': iso(at), **({'uuid': str(uuid.uuid4())} if user else {'message_id': 'm%d' % k})}
            db.execute('INSERT INTO items (chat, id, seq, kind, at, body) VALUES (?,?,?,?,?,?)', (row, k * 3, k * 3, 'user_message' if user else 'assistant_text', iso(at), json.dumps(body, ensure_ascii=False)))
    db.commit(); db.close(); old = fc(free()); end = time.time() + 200
    while time.time() < end:
        try:
            st, r = rig.http('GET', '/search?q=zzqqxx')
            if st == 200 and not r.get('incomplete') and sum(n for f, n in formats()) >= N: break
        except Exception: pass
        time.sleep(1)
    print('made by head', formats(), 'finds by head:', {q: len(rig.http('GET', '/search?limit=100&q=' + urllib.parse.quote(q))[1]['results']) for q in ('猫', 're-run', 'logword', 'truckword', 'reminderword', 'reportword', 'summaryword')}); old.terminate(); old.wait()
    QS = ['logword', 'truckword', 'reminderword', '猫', '🎉', 're-run', 'state-of-the-art', 'software', '❤', '❤️', 'zerowidth', 'reportword', 'interrupted', 'summaryword', '東京', 'plain 猫', 'c7k1', 'c%dk1' % (N - 1)]
    rig.start(); print('r3 opened it', formats()); known = None; silent = 0; rounds = 0; single = single_miss = 0; t = time.time()
    SAID = None
    db = sqlite3.connect('file:%s?mode=ro' % path, uri=True); texts = {}
    for sid, item, kind, body in db.execute('SELECT c.session_id, i.id, i.kind, i.body FROM items i JOIN chats c ON c.rowid = i.chat'):
        texts.setdefault(sid, {})[item] = json.loads(body).get('text') or ''
    db.close(); known = {i: {k: x for k, x in texts[i].items() if x not in NOT} for i in ids}
    last = {k.split()[-1]: i for i, said in known.items() for k in said.values()}
    def truth(q):
        if q.endswith('k1'): return {last[q]} if q in last else set()
        return {i for i, said in known.items() if any(oracle2.matches(oracle2.words(q), oracle2.fold(x)) for x in said.values())}
    want = {q: truth(q) for q in QS}
    while time.time() - t < 150:
        # one page only, as an app asks: what is left out must be said on it
        q = R.choice(QS[:3] + ['c%dk1' % R.randrange(N)] * 60)
        if q.endswith('k1'):
            want.setdefault(q, truth(q)); r1 = rig.http('GET', '/search?limit=100&q=' + q)[1]; hits, inc = r1['results'], r1.get('incomplete') or ({'next': 1} if r1.get('next') else None); single = single + 1; single_miss += bool(want[q] - {h['session_id'] for h in hits})
        else: hits, inc = o.pages(rig, q, 100)
        got = {h['session_id'] for h in hits} & set(ids); rounds += 1
        if got - want[q]: print('WRONG', q, len(got - want[q]))
        if want[q] - got and not inc: silent += 1; print('SILENT MISS', q, len(want[q] - got), formats())
        f = dict(formats())
        if rounds % 25 == 1: print('  %.0f s %s %r found %d of %d %s' % (time.time() - t, f, q, len(got), len(want[q]), inc), flush=True)
        if f.get(3, 0) >= N and not inc: break
    print('while it is made anew: searches', rounds, 'silent misses', silent, 'one-page searches for one chat', single, 'missed and said so', single_miss, 'after', round(time.time() - t), 's', formats())
    some = {i: known[i] for i in R.sample(ids, min(60, N))}; qs = QS + o.sampled(some, 6, seed); bad = o.audit(rig, some, qs); print('upgraded index: problems', len(bad), bad[:3])
    keep = {q: [(h['session_id'], h['item'], h['kind'], h.get('more')) for h in o.pages(rig, q, 100)[0]] for q in qs[:16]}
    rig.stop(); db = sqlite3.connect(path); up = {r[0]: r[1:] for r in db.execute("SELECT (SELECT session_id FROM chats WHERE rowid = p.chat) || ':' || first, 1 FROM search_parts p")}
    for x in ('search_chats', 'search_parts', 'search_index'): db.execute('DROP TABLE ' + x)
    db.commit(); db.close(); rig.start(); o.until_indexed(rig, 120)
    fresh = {q: [(h['session_id'], h['item'], h['kind'], h.get('more')) for h in o.pages(rig, q, 100)[0]] for q in qs[:16]}
    print('same as a fresh index:', sum(sorted(map(str, fresh[q])) == sorted(map(str, keep[q])) for q in keep), 'of', len(keep), [q for q in keep if sorted(map(str, fresh[q])) != sorted(map(str, keep[q]))][:5])
finally:
    try: old.kill()
    except Exception: pass
    rig.close()
