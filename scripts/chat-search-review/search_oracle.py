"""Chat search against what the chats say. An oracle with a matching rule of its
own (not the product's code) reads every chat through /conversation and says
which chats and messages a query must give; `audit` compares all pages of
/search (or sessions.search) with it."""
import functools, json, random, re, time, unicodedata, urllib.parse

SAID = ('user_message', 'assistant_text', 'assistant_questions', 'slash_command', 'decision')
LETTERS = str.maketrans({'đ': 'd', 'ł': 'l', 'ø': 'o', 'ı': 'i', 'ς': 'σ', '‘': "'", '’': "'", '“': '"', '”': '"', '„': '"', '\0': ' '})


HIDDEN = re.compile('[\u00ad\u061c\u180b-\u180f\u200b-\u200f\u202a-\u202e\u2060-\u206f\ufe00-\ufe0f\ufeff\U000e0000-\U000e0fff]')
DASH = re.compile('[\u058a\u05be\u2010-\u2015\u2212]')
WIDE = re.compile('[\ufb00-\ufdff\ufe10-\ufefe\uff00-\uffef][\u0300-\u036f\uff9e\uff9f]*')


@functools.lru_cache(None)
def fold(text):
    out = []
    text = WIDE.sub(lambda m: unicodedata.normalize('NFKC', m[0]), text)
    for c in ''.join(c.lower() for c in unicodedata.normalize('NFC', text)).replace('ß', 'ss'):
        d = unicodedata.normalize('NFD', c)
        out.append(d[0] if all('\u0300' <= m <= '\u036f' for m in d[1:]) else c)
    s = ''.join(c for c in out if not '\u0300' <= c <= '\u036f').translate(LETTERS)
    return re.sub(r'\s+', ' ', DASH.sub('-', HIDDEN.sub('', s)))


def words(query):
    return [fold(a or b).strip() if b else fold(a) for a, b in re.findall(r'"([^"]*)"?|(\S+)', fold(query)) if (a or b).strip()]


def matches(ws, folded):
    def one(w):
        if re.match(r'#\d', w): w = w[1:]
        pat = ('(?<![0-9])' if w[0] in '0123456789' else '') + re.escape(w) + ('(?![0-9])' if w[-1] in '0123456789' else '')
        return re.search(pat, folded)
    return bool(ws) and all(one(w) for w in ws)


def chat_items(rig, path):
    """[(item id, item)] of a whole chat, by pages."""
    got, before = [], None
    while True:
        status, p = rig.http('GET', path + '?limit=2000' + ('&before=%d' % before if before else ''))
        if status != 200: return got
        got = list(zip(p['item_ids'], p['items'])) + got
        if not p['items'] or p['window_first_seq'] <= p['first_seq']: return got
        before = p['window_first_seq']


def text_of(i):
    if i['kind'] == 'slash_command': return ('/%s %s' % (i['name'], i.get('args') or '')).strip()
    return i.get('text') or ''


def chats(rig, ids):
    """{session: {item id: text}} of what was said."""
    return {id: {n: text_of(i) for n, i in chat_items(rig, '/sessions/%s/conversation' % id) if i['kind'] in SAID and i['kind'] != 'decision' and not i.get('notice')} for id in ids}


def pages(rig, query, limit=100, bus=False, most=200):
    hits, cursor, incomplete, n = [], None, None, 0
    while n < most:
        if bus: r = rig.bus('sessions.search', dict(query=query, limit=limit, **({'cursor': cursor} if cursor else {})))
        else:
            status, r = rig.http('GET', '/search?limit=%d&q=%s%s' % (limit, urllib.parse.quote(query, safe=''), '&cursor=' + cursor if cursor else ''))
            if status != 200: raise RuntimeError('%s %s' % (status, r))
        hits += r['results']; incomplete = incomplete or r.get('incomplete'); cursor = r.get('next'); n += 1
        if not cursor: return hits, incomplete
    raise RuntimeError('paging does not end')


def audit(rig, known, queries, limit=100, bus=False, gone=()):
    """Problems, as text. `known`: chats(); `gone`: session ids that must not show."""
    bad = []
    for q in queries:
        hits, incomplete = pages(rig, q, limit, bus)
        ws = words(q); by = {}
        said_ = ''.join(w.lstrip('#') if re.match(r'#\d', w) else w for w in set(ws))
        if len(said_) < 2 and not said_ >= '\u2000': ws = []
        if len(said_) < 2 and not ws and not (incomplete or {}).get('too_short') and q.strip(): bad.append('%r: empty without too_short' % q)
        for h in hits:
            if h.get('kind') == 'reference': continue
            if (h.get('agent_id'), h['item']) in by.setdefault(h['session_id'], {}): bad.append('%r: twice %s/%s' % (q, h['session_id'], h['item']))
            by[h['session_id']][(h.get('agent_id'), h['item'])] = h
        for id in gone:
            if id in by: bad.append('%r: SHOWS DELETED %s: %s' % (q, id, [h['snippet'] for h in by[id].values()]))
        for id, said in known.items():
            want = {n for n, t in said.items() if matches(ws, fold(t))}
            have = {n for (agent, n) in by.get(id, {}) if not agent}
            if have - want: bad.append('%r: WRONG %s items %s: %s' % (q, id, sorted(have - want), [said.get(n, 'NOT IN CHAT')[:80] for n in have - want]))
            if len(have) < min(3, len(want)): bad.append('%r: MISSED %s: %d of %d shown%s, e.g. %r' % (q, id, len(have), len(want), ' (incomplete %s)' % incomplete if incomplete else '', said[sorted(want - have)[0]][:80]))
    return bad


def sampled(known, n=40, seed=1):
    """Queries cut out of what was said, so each must find something."""
    r, out = random.Random(seed), []
    texts = [t for said in known.values() for t in said.values() if len(t.strip()) > 2]
    while texts and len(out) < n:
        t = r.choice(texts); at = r.randrange(len(t)); cut = ' '.join(t[at:at + r.choice((1, 1, 2, 3, 4, 7, 12, 30))].split())
        cut = cut.replace('"', ' ').strip()
        if sum(map(len, set(fold(cut).split()))) >= 2 or ''.join(fold(cut).split()) >= '\u2000': out.append(cut)
    return out


def until_indexed(rig, wait=60):
    end = time.time() + wait
    while time.time() < end:
        r = rig.http('GET', '/search?q=zzqqxx')[1]
        if not r.get('incomplete'): return True
        time.sleep(.5)
    return False
