"""idx_check.py <data folder>: is the search index in chats.db right? No rows of nothing, parts and `upto`/`seq` as they should be, and for each
indexed message exactly the pieces its text has (my own reading of store/chats/index.rs; plain ASCII messages piece by piece, others only
by id). `fresh` compares with the index that a second engine makes of a copy whose search tables were dropped: all pieces of all."""
import collections, json, os, shutil, socket, sqlite3, subprocess, sys, time, urllib.request
SAID = ('user_message', 'assistant_text', 'assistant_questions', 'slash_command', 'decision')
def take(b, at):
    v = s = 0
    while True:
        c = b[at]; at += 1; v |= (c & 127) << s; s += 7
        if c < 128: return v, at
def decode(first, b):
    """[(third, item)] of a row of search_index."""
    out, at, third = [], 0, 0
    while at < len(b):
        d, at = take(b, at); third += d; n, at = take(b, at); end, id = at + n, first
        while at < end: d, at = take(b, at); id += d; out.append((third, id))
        assert at == end, 'a list does not end where it should'
    return out
def pieces(text):
    f, sp = [], False
    for c in text.lower():
        s = c in '\t\n\v\f\r \0'
        if not (s and sp): f.append('\0' if s else c)
        sp = s
    out, a, b = set(), '\0', '\0'
    for c in f + ['\0', '\0']:
        if a != '\0' and b != '\0': out.add((ord(a) << 7 | ord(b), ord(c)))
        a, b = b, c
    return out
def load(path):
    """{(session, agent): (facts, {item: (kind, text)}, {item: {(pair, third)}})}, problems"""
    c = sqlite3.connect('file:%s?mode=ro' % path, uri=True, timeout=30); c.execute('begin'); bad, all = [], {}
    q = lambda s, *a: c.execute(s, a).fetchall()
    chats = {r[0]: r[1:] for r in q('select rowid, session_id, agent_id, seq from chats')}
    sc = {r[0]: r[1:] for r in q('select chat, upto, seq, format from search_chats')}; parts = collections.defaultdict(list)
    for ch, first, by in q('select chat, first, bytes from search_parts order by chat, first'): parts[ch].append((first, by))
    for ch in set(sc) | set(parts) | {r[0] for r in q('select distinct chat from search_index')}:
        if ch not in chats: bad.append('index of chat %s, which is not there' % ch)
        if ch not in sc: bad.append('parts of %s without a row in search_chats' % ch)
    if q('select count(*) from items where chat not in (select rowid from chats)')[0][0]: bad.append('items of no chat')
    old = [r[0] for r in q("select name from sqlite_master where name like 'search%' and (name glob '*_old_*' or name='search_rebuild')")]
    if old: bad.append('old tables %s' % old)
    for ch, (s, a, seq) in chats.items():
        items = {r[0]: (r[1], r[2]) for r in q('select id, kind, body from items where chat=?', ch)}; upto, iseq, fmt = sc.get(ch, (0, None, None)); who = '%s/%s' % (s[:8], a)
        idx = collections.defaultdict(set); firsts = [f for f, _ in parts[ch]]
        if [f for f in firsts if f >= upto and upto]: bad.append('%s: a part at %s behind upto %s' % (who, firsts, upto))
        for first, pair, b in q('select first, pair, items from search_index where chat=?', ch):
            if first not in firsts: bad.append('%s: rows of part %s, which is none of %s' % (who, first, firsts))
            nxt = min([f for f in firsts if f > first] + [upto])
            for third, id in decode(first, b):
                if not first <= id < nxt: bad.append('%s: item %s in the part %s..%s' % (who, id, first, nxt))
                idx[id].add((pair, third))
        gone = [i for i in idx if i not in items]; notsaid = [i for i in idx if i in items and items[i][0] not in SAID]
        if gone: bad.append('%s: the index names items that are gone: %s' % (who, gone[:5]))
        if notsaid: bad.append('%s: the index names items nobody said: %s' % (who, notsaid[:5]))
        late = [i for i, (k, _) in items.items() if k in SAID and i >= upto]
        if iseq == seq and late: bad.append('%s: seq %s says it is all there, but items %s are not indexed (upto %s)' % (who, seq, late[:5], upto))
        if iseq is not None and iseq > seq: bad.append('%s: seq of the index %s is beyond the chat %s' % (who, iseq, seq))
        for i, (k, body) in items.items():
            if i >= upto or k not in ('assistant_text', 'user_message'): continue
            t = json.loads(body)['text']
            if not t.isascii(): (i in idx or not t.strip()) or bad.append('%s: item %s is not in the index: %r' % (who, i, t[:60])); continue
            want, have = pieces(t), idx.get(i, set())
            if want != have and not (not have and not_the_user(k, t)): bad.append('%s: item %s has %d pieces too many, %d missing: %r' % (who, i, len(have - want), len(want - have), t[:60]))
        all[(s, a)] = (dict(seq=seq, iseq=iseq, upto=upto, parts=len(firsts)), items, idx)
    if c.execute('pragma quick_check').fetchone()[0] != 'ok': bad.append('quick_check')
    c.close(); return all, bad
def not_the_user(k, t): return k == 'user_message' and any(t.lstrip().startswith(x) for x in ('[fleet]', '[Request interrupted', '<', '# AGENTS', 'This session is being continued', 'Caveat:'))
def copy(src, dst):
    shutil.rmtree(dst, ignore_errors=True); os.makedirs(dst + '/data'); os.makedirs(dst + '/home')
    for n in ('chats.db', 'state.db'):
        a = sqlite3.connect('file:%s/%s?mode=ro' % (src, n), uri=True, timeout=30); b = sqlite3.connect(dst + '/data/' + n); a.backup(b); a.close()
        if n == 'chats.db': b.executescript("".join('drop trigger if exists %s;' % x for x in ('search_item_deleted', 'search_item_changed', 'search_chat_deleted')) + ''.join('drop table if exists %s;' % x for x in ('search_index', 'search_parts', 'search_chats')))
        b.commit(); b.close()
def free():
    with socket.socket() as s: s.bind(('127.0.0.1', 0)); return s.getsockname()[1]
class Fresh:
    """An engine on a copy with no index, in a home without any provider's file."""
    def __init__(self, src, dst, engine, env):
        copy(src, dst); self.dst, self.api = dst, free()
        self.p = subprocess.Popen([engine, 'serve', '--hook-port', str(free()), '--api-port', str(self.api), '--db-path', dst + '/data/state.db'], env=dict(env, HOME=dst + '/home'), cwd=dst, stdout=open(dst + '/log', 'w'), stderr=subprocess.STDOUT)
        end = time.time() + 90
        while time.time() < end:
            try:
                all, _ = load(dst + '/data/chats.db')
                if all and all_indexed(all): return
            except sqlite3.Error: pass
            time.sleep(.3)
        raise RuntimeError('the copy was not indexed: %s' % {k: v[0] for k, v in all.items() if v[0]['seq'] != v[0]['iseq']})
    def http(self, verb, path):
        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open('http://127.0.0.1:%d%s' % (self.api, path), timeout=60) as r: return r.status, json.loads(r.read())
    def close(self): self.p.kill(); self.p.wait(); shutil.rmtree(self.dst, ignore_errors=True)
def all_indexed(all): return all_(v[0]['seq'] == v[0]['iseq'] for v in all.values())
all_ = __builtins__.all if hasattr(__builtins__, 'all') else __builtins__['all']
def compare(mine, fresh):
    """Both as `load` gives them: every piece of every indexed item."""
    bad = []
    if set(mine) != set(fresh): bad.append('chats differ: %s' % (set(mine) ^ set(fresh)))
    for k in set(mine) & set(fresh):
        (f, items, a), (_, items2, b) = mine[k], fresh[k]
        if {i: v for i, v in items.items()} != {i: v for i, v in items2.items()}: bad.append('%s: the copy has other items' % (k,)); continue
        for i in set(a) | set(b):
            if i < f['upto'] and a.get(i, set()) != b.get(i, set()): bad.append('%s item %s: %d pieces too many, %d missing' % (k, i, len(a.get(i, set()) - b.get(i, set())), len(b.get(i, set()) - a.get(i, set()))))
    return bad
if __name__ == '__main__':
    all, bad = load(sys.argv[1] + '/chats.db'); print(len(all), 'chats', sum(len(v[2]) for v in all.values()), 'messages indexed,', sum(len(s) for v in all.values() for s in v[2].values()), 'pieces'); print(*bad or ['right'], sep='\n')
