#!/usr/bin/env python3
"""After a delete from History, nothing of the chat may be in the files.

  deletes.py NEW OLD HOME [plain reader indexing kill old damaged ...]

On a copy of HOME. Looks for the chat's marks (needleN, answerN, toolonlyN), for
whole messages of it, and for the rows the search index had of it, in the raw
bytes of everything in the data folder.
"""
import json, mmap, os, random, shutil, sqlite3, sys, threading, time
from bench import Engine, db, index_state
from faults import say, found, wait_indexed, logged, digest, same, check


def chat_of(home, n):
    """The session with needleN, and bytes that are only of it."""
    c = db(home)
    row = c.execute("SELECT c.rowid, c.session_id FROM chats c JOIN items i ON i.chat=c.rowid WHERE c.agent_id='' AND i.id=1 AND i.body LIKE ?", ('{"text":"needle%d %%' % n,)).fetchone()
    chats = [r[0] for r in c.execute('SELECT rowid FROM chats WHERE session_id=?', (row[1],))]
    marks = {b'needle%d ' % n: 'mark', b'answer%d ' % n: 'mark', b'toolonly%d"' % n: 'mark'}
    for chat in chats:
        for body, in c.execute("SELECT body FROM items WHERE chat=? AND length(body)>300 ORDER BY id LIMIT 80", (chat,)):
            uniq = body.encode()
            at = uniq.find(b'"uuid"') if b'"uuid"' in uniq else uniq.find(b'"message_id"')
            at = at if at > 0 else uniq.find(b'tool_use_id')
            if at > 0:
                marks[uniq[at:at + 50]] = 'message id'
        try:
            for blob, in c.execute('SELECT items FROM search_index WHERE chat=? AND length(items) BETWEEN 200 AND 3000 ORDER BY length(items) DESC LIMIT 40', (chat,)):
                for at in (0, len(blob) // 2, len(blob) - 80):
                    marks[bytes(blob[at:at + 80])] = 'index row'
        except sqlite3.OperationalError:
            pass
    return row[1], chats, marks


def left(home, marks):
    out = {}
    for folder, _, names in os.walk(home + '/data'):
        for name in names:
            path = os.path.join(folder, name)
            if os.path.getsize(path) == 0:
                continue
            with open(path, 'rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as m:
                for mark, kind in marks.items():
                    if m.find(mark) >= 0:
                        out.setdefault(name + ': ' + kind, 0)
                        out[name + ': ' + kind] += 1
    return out


def rows_left(home, chats, sid):
    c, out = db(home), {}
    for table in ('items', 'search_index', 'search_parts', 'search_chats'):
        try:
            n = c.execute('SELECT COUNT(*) FROM %s WHERE chat IN (%s)' % (table, ','.join(map(str, chats)))).fetchone()[0]
            if n:
                out[table] = n
        except sqlite3.OperationalError as e:
            out[table] = str(e)
    return out


def not_others(home, marks):
    """Without the index rows that a chat which is still there has as well."""
    c, out = db(home), {}
    for mark, kind in marks.items():
        try:
            if kind == 'index row' and c.execute('SELECT 1 FROM search_index WHERE instr(items, ?) LIMIT 1', (mark,)).fetchone():
                continue
        except sqlite3.DatabaseError:
            pass
        out[mark] = kind
    return out


def until_gone(home, marks, timeout=40):
    marks = not_others(home, marks)
    t = time.time()
    while time.time() - t < timeout:
        rest = left(home, marks)
        if not rest:
            return dict(clean_after_s=round(time.time() - t, 2))
        time.sleep(.3)
    return dict(LEFT=rest, waited_s=timeout)


def delete(e, sid):
    t = time.time()
    status, reply = e.get('/sessions/%s/forget' % sid, {})
    return dict(status=status, reply=reply, ms=round((time.time() - t) * 1000))


def plain(new, home, old):
    e = Engine(new, home)
    wait_indexed(e, home)
    for n in (0, 30, 31):
        sid, chats, marks = chat_of(home, n)
        kinds = {k: list(marks.values()).count(k) for k in set(marks.values())}
        assert left(home, marks), 'the marks are in the files before'
        say(case='plain', n=n, looked_for=kinds, before=left(home, marks), delete=delete(e, sid), rows=rows_left(home, chats, sid), after=until_gone(home, marks), search=found(e, 'needle%d' % n)['hits'])
    e.stop()


def many(new, home, old):
    """Chats next to each other in the file go one by one: a page SQLite moves
    rows from or to must not keep a copy."""
    e = Engine(new, home)
    wait_indexed(e, home)
    gone, marks = [], {}
    for n in range(10, 70):
        sid, chats, its = chat_of(home, n)
        gone.append(sid)
        for mark, kind in list(its.items())[:3] + list(its.items())[3::8]:
            marks[mark] = kind
    took = [delete(e, sid)['ms'] for sid in gone]
    time.sleep(2)
    marks = not_others(home, marks)
    rest = {m: k for m, k in marks.items() if left(home, {m: k})}
    say(case='60 chats one after another', looked_for=len(marks), LEFT=left(home, rest), examples=[repr(m[:60]) for m in list(rest)[:4]], delete_ms=[min(took), max(took)], **check(home))
    e.stop()
    say(case='after the engine stopped', LEFT=left(home, rest))


def reader(new, home, old):
    e = Engine(new, home)
    wait_indexed(e, home)
    sid, chats, marks = chat_of(home, 32)
    c = sqlite3.connect(home + '/data/chats.db', isolation_level=None)
    c.execute('BEGIN')
    c.execute('SELECT COUNT(*) FROM chats').fetchone()
    done = delete(e, sid)
    say(case='reader open', delete=done, rows=rows_left(home, chats, sid), held=left(home, marks), search=found(e, 'needle32')['hits'])
    c.execute('COMMIT')
    say(case='reader closed', after=until_gone(home, marks))
    sid, chats, marks = chat_of(home, 33)
    c.execute('BEGIN')
    c.execute('SELECT COUNT(*) FROM chats').fetchone()
    done = delete(e, sid)
    e.stop()
    say(case='engine stopped with a reader open', delete=done, held=left(home, marks))
    c.execute('COMMIT')
    c.close()
    e = Engine(new, home)
    say(case='and started again', after=until_gone(home, marks))
    e.stop()


def no_index(home):
    c = sqlite3.connect(home + '/data/chats.db')
    for t in ('search_chats', 'search_parts', 'search_index'):
        c.execute('DROP TABLE IF EXISTS ' + t)
    for t in ('search_item_deleted', 'search_item_changed', 'search_chat_deleted'):
        c.execute('DROP TRIGGER IF EXISTS ' + t)
    c.commit()
    c.execute('PRAGMA wal_checkpoint(TRUNCATE)')
    c.close()


def indexing(new, home, old):
    """Chat 0 is the longest: its delete comes while its parts are made."""
    no_index(home)
    e = Engine(new, home)
    sid, chats, marks = chat_of(home, 0)
    t = time.time()
    while time.time() - t < 60 and not db(home).execute('SELECT 1 FROM search_parts WHERE chat=?', (chats[0],)).fetchone():
        time.sleep(.002)
    sid, chats, marks = chat_of(home, 0)
    say(case='while it is indexed', parts=db(home).execute('SELECT COUNT(*) FROM search_parts WHERE chat=?', (chats[0],)).fetchone()[0], delete=delete(e, sid))
    say(rows=rows_left(home, chats, sid), after=until_gone(home, marks), rest_s=wait_indexed(e, home), again=rows_left(home, chats, sid), still=left(home, marks))
    e.stop()


def importing(new, home, old):
    """HOME as `gen.py files` makes it: deletes while the chats come in."""
    c = sqlite3.connect(home + '/data/state.db')
    c.execute('PRAGMA secure_delete=ON')
    # The folder moved.
    for sid, path in c.execute('SELECT id, transcript_path FROM sessions').fetchall():
        kind = '/.claude/' if '/.claude/' in path else '/.codex/'
        c.execute('UPDATE sessions SET transcript_path=? WHERE id=?', (home + kind + path.split(kind, 1)[1], sid))
    c.commit()
    order = [r for r in c.execute('SELECT id, first_prompt FROM sessions ORDER BY last_event_at DESC')]
    c.close()
    e = Engine(new, home)
    count = lambda: db(home).execute('SELECT COUNT(*) FROM chats').fetchone()[0]
    e.search('session')
    while not count():
        time.sleep(.002)
    done, seen = [], 0
    until = time.time() + 30
    while len(done) < 40 and time.time() < until:
        # The next one to come in, and one that came in just now.
        n = count()
        for at in (n + 1, n, max(0, n - 2)):
            if at < len(order) and order[at][0] not in done:
                delete(e, order[at][0])
                done.append(order[at][0])
        seen += 1
        time.sleep(.01)
    marks = {p.split(' ')[0].encode() + b' ': 'mark' for s, p in order if s in done}
    say(case='40 deletes during an import', deleted=len(done), chats_by_then=count())
    t = time.time()
    while time.time() - t < 60 and e.get('/search?q=session')[1].get('incomplete'):
        time.sleep(.3)
    say(imported_s=round(time.time() - t, 1), chats=count(), sessions=len(order), back=[s for s in done if db(home).execute('SELECT 1 FROM chats WHERE session_id=?', (s,)).fetchone()], after=until_gone(home, marks, 20), indexed=wait_indexed(e, home, 30), log=logged(home))
    e.stop()
    e = Engine(new, home)
    time.sleep(14)
    say(case='next start', chats=count(), after=until_gone(home, marks, 10), **{'problem': e.problem})
    e.stop()


def streamed(new, home, old):
    """Replies that grew in the file word by word, several at a time; then all of
    them are deleted. Each agent process marks its words with z<pid>z."""
    import bench, re, uuid
    from collections import Counter
    source = open(os.environ['AGENTS_PY']).read()
    source = source.replace('WORDS = 40', 'WORDS = 250').replace("'t%d-%s%d ' % (turn, part, n)", "'z%dz%d-%s%d ' % (os.getpid(), turn, part, n)").replace('time.sleep(0.01)', 'time.sleep(0.004)')
    with open(home + '/agent', 'w') as f:
        f.write(source)
    os.chmod(home + '/agent', 0o755)
    look = re.compile(rb'z\d+z\d+-[abc]\d+')
    def count(everything=False):
        # Of processes that no chat which is there has anything of.
        live = set()
        for body, in db(home).execute("SELECT body FROM items WHERE body LIKE '%z%-_1 %'"):
            live |= set(re.findall(r'z(\d+)z\d+-', body))
        out = {}
        for name in ('chats.db', 'chats.db-wal', 'state.db', 'state.db-wal'):
            if os.path.exists(home + '/data/' + name):
                with open(home + '/data/' + name, 'rb') as f:
                    found = look.findall(f.read())
                out[name] = len(found) if everything else sum(m.split(b'z')[1].decode() not in live for m in found)
        return out
    e = Engine(new, home)
    for turn in range(3):
        sids = [str(uuid.uuid4()) for _ in range(10)]
        for n, sid in enumerate(sids):
            bench.spawn(e, bench.LIVE[n % 5], sid, 'streams')
        for _ in range(2):
            time.sleep(4)
            for sid in sids:
                e.get('/sessions/%s/message' % sid, {'text': 'more please'})
        time.sleep(6)
        for sid in sids:
            e.get('/sessions/%s/signal' % sid, {'signal': 'SIGTERM'})
        time.sleep(2)
        before = count(True)
        status = Counter(delete(e, sid)['status'] for sid in random.sample(sids, 5 if turn < 3 else 10))
        time.sleep(3)
        say(case='streamed, round %d' % turn, before=before, delete=dict(status), LEFT=count(), kept_rows=db(home).execute("SELECT COUNT(*) FROM items WHERE body LIKE '%z%z1-a1 %'").fetchone()[0])
    e.stop()
    data = open(home + '/data/chats.db', 'rb').read()
    at = [m.start() for m in look.finditer(data)] if count()['chats.db'] else []
    pages = Counter(a // 4096 + 1 for a in at)
    c = db(home)
    if pages:
        say(stopped=count(), pages=[(p, n, c.execute('SELECT name, pagetype, ncell, unused FROM dbstat WHERE pageno=?', (p,)).fetchone()) for p, n in pages.most_common(6)], example=repr(data[at[0]:at[0] + 120]))
    else:
        say(stopped=count())


def kill(new, home, old):
    """kill -9 after random moments of a delete, then a new start."""
    e = Engine(new, home)
    wait_indexed(e, home)
    for turn in range(12):
        n = 0 if turn == 0 else 1 if turn == 1 else 40 + turn
        sid, chats, marks = chat_of(home, n)
        others = {k: v for k, v in digest(home).items() if k[0] != sid}
        wait = random.choice([.0005, .002, .005, .01, .02, .05])
        t = threading.Thread(target=lambda: quiet(delete, e, sid))
        t.start()
        time.sleep(wait)
        e.kill()
        t.join()
        then = rows_left(home, chats, sid)
        e = Engine(new, home)
        time.sleep(1.5)
        status = e.get('/sessions/%s/conversation' % sid)
        listed = any(r.get('session_id', r.get('id')) == sid for r in rows(e))
        gone = not rows_left(home, chats, sid).get('items')
        say(case='killed %.1f ms in' % (wait * 1000), n=n, rows_then=then, gone=gone, in_history=listed, search=found(e, 'needle%d' % n)['hits'],
            after=until_gone(home, marks, 40) if gone else 'the chat is still there, whole: %s' % (n,), others=same(others, {k: v for k, v in digest(home).items() if k[0] != sid}))
    say(indexed_s=wait_indexed(e, home), **check(home), log=logged(home))
    e.stop()


def quiet(f, *a):
    try:
        return f(*a)
    except Exception:
        pass


def rows(e):
    out, before = [], None
    for _ in range(40):
        reply = e.get('/history?limit=200' + ('&before=' + before if before else ''))[1]
        if not isinstance(reply, dict):
            return out
        out += reply.get('sessions') or reply.get('rows') or []
        before = reply.get('next')
        if not before:
            break
    return out


def old(new, home, old_bin):
    """The version before deletes an indexed chat; also one without saved chats."""
    e = Engine(new, home)
    wait_indexed(e, home)
    sid, chats, marks = chat_of(home, 34)
    e.stop()
    e = Engine(old_bin, home)
    say(case='deleted by the old version', delete=delete(e, sid), after=until_gone(home, marks), rows=rows_left(home, chats, sid))
    e.stop()
    e = Engine(new, home)
    time.sleep(3)
    say(case='then the new one', after=until_gone(home, marks), rows=rows_left(home, chats, sid), search=found(e, 'needle34'), **check(home))
    e.stop()


def damaged(new, home, old):
    """Damage in the index where the chat is, then its delete."""
    e = Engine(new, home)
    wait_indexed(e, home)
    sid, chats, marks = chat_of(home, 0)
    e.stop()
    path = home + '/data/chats.db'
    c = sqlite3.connect(path)
    size = c.execute('PRAGMA page_size').fetchone()[0]
    pages = [r[0] for r in c.execute("SELECT pageno FROM dbstat WHERE name='search_index' AND pagetype='leaf' ORDER BY RANDOM() LIMIT 30")]
    c.close()
    with open(path, 'r+b') as f:
        for page in pages:
            f.seek((page - 1) * size)
            f.write(os.urandom(size))
    e = Engine(new, home)
    done = delete(e, sid)
    time.sleep(2)
    say(case='30 pages of the index damaged', delete=done, rows=rows_left(home, chats, sid), after=until_gone(home, marks, 20), tables=[r[0] for r in db(home).execute("SELECT name FROM sqlite_master WHERE name LIKE 'search%'")])
    say(indexed_s=wait_indexed(e, home, 60), after=until_gone(home, marks, 40), log=logged(home), **index_state(home))
    e.stop()
    e = Engine(new, home)
    time.sleep(3)
    say(case='next start', after=until_gone(home, marks, 10), search=found(e, 'needle0'), other=found(e, 'needle5'), tables=[r[0] for r in db(home).execute("SELECT name FROM sqlite_master WHERE name LIKE 'search%'")])
    e.stop()


def main():
    new, old_bin, home, *cases = sys.argv[1:]
    for case in cases or ['plain', 'many', 'reader', 'indexing', 'kill', 'old', 'damaged']:
        copy = '%s-del-%s' % (os.path.abspath(home), case)
        shutil.copytree(home, copy, ignore=shutil.ignore_patterns('engine.log'))
        try:
            globals()[case](os.path.abspath(new), copy, os.path.abspath(old_bin))
        finally:
            shutil.rmtree(copy)


if __name__ == '__main__':
    main()
