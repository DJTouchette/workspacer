"""Going back to an older engine from a special state, and forward again; 200 chats (60 MB) of all seven providers made by kit/speed/gen.py.
   states.py prepare | states.py index|import|damage|delete_new|delete_old|rewrite OLD [runs] [seed]      source kit/env.sh first"""
import sys, threading
from lib import *

BULK, FILES = ROOT + '/bulk', ROOT + '/files'


def prepare():
    for home, kind, chats, mb in ((BULK, 'saved', 200, 60), (FILES, 'files', 200, 60)):
        shutil.rmtree(home, ignore_errors=True); os.makedirs(home)
        e = Engine('head', home); time.sleep(1); e.stop()
        print(subprocess.run([sys.executable, S + '/kit/speed/gen.py', kind, home, '--chats', str(chats), '--mb', str(mb)], capture_output=True, text=True))


def copy(home, name):
    to = '%s/%s' % (ROOT, name); shutil.rmtree(to, ignore_errors=True)
    shutil.copytree(home, to, ignore=shutil.ignore_patterns('engine.log', 'hook', 'agent', 'agy*', 'claude'))
    c = sqlite3.connect(to + '/data/state.db')
    for sid, p in c.execute('SELECT id, transcript_path FROM sessions WHERE transcript_path IS NOT NULL').fetchall():
        kind = '/.claude/' if '/.claude/' in p else '/.codex/'
        c.execute('UPDATE sessions SET transcript_path=? WHERE id=?', (to + kind + p.split(kind, 1)[1], sid))
    c.commit(); c.close(); return to


def needles(home):
    """{session: n}, from the first prompts"""
    return {s: int(re.match(r'needle(\d+) ', p).group(1)) for s, p in db(home, 'state.db').execute('SELECT id, first_prompt FROM sessions') if p and p.startswith('needle')}


def untouched_digest(home):
    """Of a copy, so that the old engine is the first to open what a kill left."""
    t = home + '-look'; shutil.rmtree(t, ignore_errors=True); os.makedirs(t); shutil.copytree(home + '/data', t + '/data', ignore=shutil.ignore_patterns('transcripts'))
    try: return digest(t)
    finally: shutil.rmtree(t)


def tables(home): return sorted(r[0] for r in db(home).execute("SELECT name FROM sqlite_master WHERE name GLOB 'search*_old_*' OR name='search_rebuild'"))


def chats_of(home, sid): return [r[0] for r in db(home).execute('SELECT rowid FROM chats WHERE session_id=?', (sid,))]


def old_part(home, old, want, n_del, label, kill=None):
    """The older engine on it: starts, every chat as it was, deletes n_del of them, talks in new chats and in a stopped one. Returns what it did."""
    before = untouched_digest(home); wal = os.path.getsize(home + '/data/chats.db-wal') if os.path.exists(home + '/data/chats.db-wal') else 0
    e = Engine(old, home); bad = []
    if e.problem: bad.append('PROBLEM on old: ' + e.problem)
    d = same(before, digest(home))
    if d['lost'] or d['changed']: bad.append('old start changed chats: %s' % {k: len(v) for k, v in d.items()})
    gone = []
    for sid in want['delete'][:n_del]:
        st, rep = e.get('/sessions/%s/forget' % sid, {})
        if st == 200: gone.append(sid)
        if st != 200 or 'chat_left' in str(rep): bad.append('forget on old: %s %s' % (st, str(rep)[:250]))
    o = Oracle()
    for kind in ('claude', 'codex', 'copilot', 'acp'):
        id, c = str(uuid.uuid4()), code(); e.launch(kind, id, 'please zu%s now' % c); o.s[id] = dict(kind=kind, codes=[c], gone=[])
    time.sleep(3); bad += o.check(e, label + ': new chats on ' + old, search=False)
    for id in o.s: e.end(id)
    time.sleep(.5); w = e.warnings()
    print('   on %s: up %ss, -wal had %d KB, deleted %d, warnings %s' % (old, e.ready, wal // 1024, len(gone), w[-3:]), flush=True)
    for b in bad: print('      on %s: %s' % (old, b), flush=True)
    (e.kill if kill else e.stop)(); return before, gone, o, bad


def forward(home, before, gone, o, names, label, timeout=60):
    """Head again: everything is found or the answer says it may be missing; nothing deleted is."""
    bad = []; names = dict(names); dele = {s: names.pop(s) for s in gone if s in names}
    e = Engine('head', home)
    if e.problem: bad.append('PROBLEM on head: ' + e.problem)
    left, silent, first = dict(names), [], None
    while left and time.time() - e.t0 < timeout:
        for s, n in list(left.items()):
            a = e.search('needle%d' % n)
            if any(h['session_id'] == s for h in a['results']): del left[s]
            elif not a.get('incomplete'): silent.append((n, round(time.time() - e.t0, 1)))
        if first is None: first = len(left)
        time.sleep(.3)
    found = round(time.time() - e.t0, 1); whole = None
    while time.time() - e.t0 < timeout:
        if not e.search('needle3').get('incomplete') and behind(home) == 0 and not tables(home): whole = round(time.time() - e.t0, 1); break
        time.sleep(.3)
    if left: bad.append('NEVER found: %s' % list(left.values())[:10])
    if silent: bad.append('SILENT about a chat it did not find: %s' % silent[:8])
    if whole is None: bad.append('not whole after %ds: behind %s tables %s %s' % (timeout, behind(home), tables(home), e.search('needle3').get('incomplete')))
    bad += o.check(e, label + ': what the old one added')
    for s, n in dele.items():
        for q in ('needle%d' % n, 'answer%d' % n):
            if any(h['session_id'] == s for h in e.search(q)['results']): bad.append('DELETED is found: ' + q)
        if e.items(s): bad.append('DELETED is shown: needle%d' % n)
    n = [s for s in gone if chats_of(home, s)]
    if n: bad.append('rows of deleted chats (subagents too) are left: %s' % n)
    time.sleep(3); raw = raw_has(home, ['%s%d ' % (w, n) for n in dele.values() for w in ('needle', 'answer')] + ['toolonly%d"' % n for n in dele.values()])
    if raw: bad.append('BYTES of deleted chats: %s' % raw)
    if before is not None:
        d = same(before, digest(home), but=gone)
        if d['lost'] or d['changed']: bad.append('chats lost %s changed %s' % (d['lost'][:5], d['changed'][:5]))
    for f in ('chats.db', 'state.db'):
        if sound(home, f) != 'ok': (print if 'not noticed' in label else bad.append)('      %s: %s%s' % (f, sound(home, f), ' (damage in index pages nobody has read yet)' if 'not noticed' in label else ''))
    w = e.warnings(); e.stop()
    print('%-5s %s: %d of %d not found at first, all %ss after the start, index whole %ss; warnings %s' % ('FAIL' if bad else 'ok', label, first or 0, len(names), found, whole, w[-3:]), flush=True)
    for b in bad: print('      ' + b, flush=True)
    return len(bad)


def finish(home, bad):
    kill_all(home)
    if not bad: shutil.rmtree(home, ignore_errors=True)


def index(old, r):
    """kill -9 of head in the middle of indexing."""
    home = copy(BULK, 'index-' + old); names = needles(home); e = Engine('head', home); goal = r.randrange(5, 200)
    while True:
        b = behind(home)
        if isinstance(b, int) and b < 290 - goal or time.time() - e.t0 > 30: break
    e.kill(); b = behind(home); order = list(names); r.shuffle(order)
    got = old_part(home, old, {'delete': order}, 6, 'index', kill=r.random() < .5)
    bad = len(got[3]) + forward(home, *got[:3], names, 'killed with %s chats to index, %s' % (b, old)); finish(home, bad); return bad


def count(home): return db(home).execute('SELECT COUNT(DISTINCT session_id) FROM chats').fetchone()[0]


def import_(old, r):
    """kill -9 of head in the middle of the import; the old one deletes ones that are in, and ones that are not."""
    home = copy(FILES, 'import-' + old); names = needles(home); e = Engine('head', home); goal = r.randrange(5, 190); e.search('session')
    while count(home) < goal and time.time() - e.t0 < 40: pass
    e.kill(); n = count(home); there = {s for s, in db(home).execute('SELECT session_id FROM chats')}
    inn, out = [s for s in names if s in there], [s for s in names if s not in there]; r.shuffle(inn); r.shuffle(out)
    last = db(home).execute('SELECT session_id FROM chats ORDER BY rowid DESC LIMIT 1').fetchone()[0]
    order = [last] + [s for s in inn if s != last][:3] + out[:3]
    got = old_part(home, old, {'delete': order}, 7, 'import', kill=r.random() < .5)
    # A chat that was half in grows on the way forward (and on pr3, which imports too): no digest.
    bad = len([b for b in got[3] if 'changed chats' not in b]) + forward(home, None, *got[1:3], names, 'killed with %d of 200 imported, %s' % (n, old)); finish(home, bad); return bad


def damage(old, r):
    """Pages of search_index overwritten; head makes it anew and is killed on the way: at the start, half way, or while the old tables go. MUCH=1: half of all its pages; WHEN=begun|half|rebuild|not noticed."""
    when = os.environ.get('WHEN') or r.choice(['begun', 'half', 'rebuild', 'not noticed'])
    home = copy(BULK, 'damage-' + old); names = needles(home); e = Engine('head', home)
    e.until(lambda: behind(home) == 0, 60); e.stop(); p = home + '/data/chats.db'
    c = sqlite3.connect(p); c.execute('PRAGMA wal_checkpoint(TRUNCATE)'); size = c.execute('PRAGMA page_size').fetchone()[0]
    pages = [x[0] for x in c.execute("SELECT pageno FROM dbstat WHERE name='search_index'")]; pages = r.sample(pages, len(pages) // 2 if os.environ.get('MUCH') else 3); c.close()
    with open(p, 'r+b') as f:
        for x in pages: f.seek((x - 1) * size); f.write(r.randbytes(size))
    if when != 'not noticed':
        e = Engine('head', home); stop = [False]
        def ask():
            for n in list(names.values()) * 3:
                if stop[0]: return
                try: e.search('needle%d answer' % n)
                except Exception: return
        t = threading.Thread(target=ask); t.start(); seen = False
        while time.time() - e.t0 < 60:
            try: ts = tables(home)
            except sqlite3.DatabaseError: continue
            if ts: seen = True
            if when == 'begun' and ts or when == 'half' and ts and isinstance(behind(home), int) and behind(home) < 120: break
            if when == 'rebuild' and ('search_rebuild' in ts or seen and not ts): break
        stop[0] = True; e.kill(); t.join()
    ts = tables(home); order = list(names); r.shuffle(order)
    got = old_part(home, old, {'delete': order}, 6, 'damage', kill=r.random() < .5)
    bad = len(got[3]) + forward(home, *got[:3], names, 'index damaged, killed %s with tables %s, %s' % (when, ts, old), 90); finish(home, bad); return bad


def one_delete(first, second, r, label):
    """kill -9 of `first` at a random moment of a delete, then `second`, then head: the chat is whole everywhere or gone everywhere."""
    home = copy(BULK, 'delete-%s-%s' % (first, second)); names = needles(home); e = Engine('head', home); e.until(lambda: behind(home) == 0, 60); bad = 0; done = []
    if first != 'head': e.stop(); e = Engine(first, home)
    for turn in range(8):
        order = [s for s in names if s not in done]; sid = min(order, key=names.get) if turn < 2 else r.choice(order); n = names[sid]; done.append(sid)
        before = digest(home); mine = [k for k in before if k[0] == sid]; wait = r.choice([.0005, .002, .004, .008, .015, .03])
        def go():
            try: e.get('/sessions/%s/forget' % sid, {})
            except Exception: pass
        t = threading.Thread(target=go); t.start(); time.sleep(wait); e.kill(); t.join()
        for v in (second, 'head'):
            e = Engine(v, home); time.sleep(1.5); now = digest(home); left = [k for k in mine if k in now]
            row = db(home, 'state.db').execute('SELECT COUNT(*) FROM sessions WHERE id=?', (sid,)).fetchone()[0]; items = e.items(sid); faults = []
            if not left and row: faults.append('the chat is gone, the session is still in History')
            if left and not row: faults.append('the session is gone from History, %d chats still in chats.db' % len(left))
            if left and any(now[k] != before[k] for k in left) or left and len(left) != len(mine): faults.append('only part of it is left')
            if not row and items: faults.append('gone but shown')
            d = same(before, now, but=done)
            if d['lost'] or d['changed']: faults.append('others: %s' % d)
            if v == 'head':
                h = [x for x in e.search('needle%d' % n)['results'] if x['session_id'] == sid]
                if bool(h) != bool(row): faults.append('search finds %d, row %d, %s' % (len(h), row, e.search('needle%d' % n).get('incomplete')))
                if not row:
                    marks = ['needle%d ' % n, 'answer%d ' % n, 'toolonly%d"' % n]; e.until(lambda: not raw_has(home, marks), 20); raw = raw_has(home, marks)
                    if raw: faults.append('BYTES %s' % raw)
            print('%-5s %s needle%d killed %.1f ms in, then %s: %s' % ('FAIL' if faults else 'ok', label, n, wait * 1000, v, faults or ('gone' if not row else 'whole')), flush=True); bad += len(faults)
            if v != 'head' or first != 'head': e.stop()
        if first != 'head': e = Engine(first, home)
    e.stop(); finish(home, bad); return bad


def delete_new(old, r): return one_delete('head', old, r, 'delete on head')
def delete_old(old, r): return one_delete(old, 'head', r, 'delete on ' + old)


def rewrite(old, r):
    """What an old engine can do to indexed chats, with its own SQLite (3.46.0): delete an item, rewrite one, cut the end off, go on with a reply. All in the writer's words."""
    home = copy(BULK, 'rewrite-' + old); names = needles(home); e = Engine('head', home); e.until(lambda: behind(home) == 0, 60); (e.stop if r.random() < .5 else e.kill)()
    c = db(home); sql, must, never, touched = [], [], [], []
    for chat, sid in r.sample(c.execute("SELECT rowid, session_id FROM chats WHERE agent_id=''").fetchall(), 40):
        ids = [x[0] for x in c.execute("SELECT id FROM items WHERE chat=? AND kind IN ('user_message','assistant_text') ORDER BY id", (chat,))]
        if len(ids) < 6: continue
        touched.append(sid); id = r.choice(ids[1:]); w = code(); t = '{"text":"now zu%s here"}' % w; what = r.choice(['delete', 'rewrite', 'cut', 'grow']); head = c.execute('SELECT seq FROM chats WHERE rowid=?', (chat,)).fetchone()[0]
        # the words of an item that only it has
        def own(i):
            b = json.loads(c.execute('SELECT body FROM items WHERE chat=? AND id=?', (chat, i)).fetchone()[0])['text']
            f = [x for x in re.findall(r'\b[0-9a-f]{8}\b', b)]; return f[:1]
        if what == 'delete': never += [(x, sid) for x in own(id)]; sql.append('DELETE FROM items WHERE chat=%d AND id=%d;' % (chat, id))
        if what == 'rewrite': never += [(x, sid) for x in own(id)]; must.append((w, sid)); sql.append("INSERT INTO items (chat,id,seq,kind,at,body) VALUES (%d,%d,%d,'user_message',NULL,'%s') ON CONFLICT (chat,id) DO UPDATE SET seq=excluded.seq, kind=excluded.kind, at=excluded.at, body=excluded.body;" % (chat, id, head + 1, t))
        if what == 'cut':
            for i in ids[ids.index(id):]: never += [(x, sid) for x in own(i)]
            sql.append('DELETE FROM items WHERE chat=%d AND id>=%d;' % (chat, id)); must.append((w, sid))
            sql.append("INSERT INTO items (chat,id,seq,kind,at,body) VALUES (%d,%d,%d,'user_message',NULL,'%s');" % (chat, head + 1, head + 1, t))
        if what == 'grow':
            for k in range(1, 30, 7): sql.append("INSERT INTO items (chat,id,seq,kind,at,body) VALUES (%d,%d,%d,'assistant_text',NULL,'%s') ON CONFLICT (chat,id) DO UPDATE SET seq=excluded.seq, kind=excluded.kind, at=excluded.at, body=excluded.body;" % (chat, head + 1, head + k, t.replace(' here', ' here' * k)))
            must.append((w, sid))
        sql.append('UPDATE chats SET seq=%d, revision=revision+1 WHERE rowid=%d;' % (head + 40, chat))
    c.close(); how = [SQ346, home + '/data/chats.db'] + (['die'] if r.random() < .5 else [])
    p = subprocess.run(how, input='PRAGMA secure_delete=ON; BEGIN IMMEDIATE;' + '\n'.join(sql) + 'COMMIT;', text=True, capture_output=True); assert not p.stderr, p.stderr
    before = digest(home); e = Engine('head', home); bad = []; silent = []; gone_at = None
    for w, sid in must:
        a = e.search(w)
        if not any(h['session_id'] == sid for h in a['results']): silent.append((w, a.get('incomplete')))
    def wrong(): return [(w, s[:8]) for w, s in never if any(h['session_id'] == s and json.loads('1') for h in e.search(w)['results']) and not db(home).execute("SELECT 1 FROM items i JOIN chats c ON c.rowid=i.chat WHERE c.session_id=? AND i.kind IN ('user_message','assistant_text') AND instr(i.body, ?)", (s, w)).fetchone()]
    if silent: bad.append('not found at once: %s' % silent[:5])
    if wrong(): bad.append('taken out but FOUND: %s' % wrong()[:5])
    e.until(lambda: behind(home) == 0, 60); t = round(time.time() - e.t0, 1)
    miss = [w for w, s in must if not any(h['session_id'] == s for h in e.search(w)['results'])] + ['needle%d' % n for s, n in names.items() if s not in touched and not any(h['session_id'] == s for h in e.search('needle%d' % n)['results'])]
    if miss: bad.append('not found: %s' % miss[:5])
    if wrong(): bad.append('taken out but FOUND after indexing: %s' % wrong()[:5])
    d = same(before, digest(home))
    if d['lost'] or d['changed']: bad.append(str(d))
    e.stop()
    if sound(home) != 'ok': bad.append(sound(home))
    print('%-5s rewritten by 3.46.0 in %d chats: %d words to find, %d not to find, index whole after %ss' % ('FAIL' if bad else 'ok', len(touched), len(must), len(never), t))
    for b in bad: print('      ' + b)
    finish(home, bad); return len(bad)


if __name__ == '__main__':
    if sys.argv[1] == 'prepare': prepare(); sys.exit()
    what, old = sys.argv[1:3]; runs = int(sys.argv[3]) if len(sys.argv) > 3 else 1; seed = int(sys.argv[4]) if len(sys.argv) > 4 else 1; out = []
    for k in range(runs):
        r = random.Random(seed + k); random.seed(seed + k)
        out.append({'import': import_}.get(what, globals().get(what))(old, r))
    print('FAULTS', what, old, out)
