"""A second opinion on what a search must find, written from the docs and not from the code: round 1's
search_oracle.py plus the new rules (hyphens, invisible characters, one character).  Imported by the others."""
import functools, re, unicodedata as U
import search_oracle as o
IGN = set(range(0x180b, 0x1810)) | set(range(0xfe00, 0xfe10)) | set(range(0xe0000, 0xe1000)) | set(range(0x200b, 0x2010)) | set(range(0x202a, 0x202f)) | set(range(0x2060, 0x2070)) | {0xad, 0x61c, 0xfeff}
DASH = {'\u058a', '\u05be', '\u2212'} | {chr(c) for c in range(0x2010, 0x2016)}
WIDE = re.compile('[\ufb00-\ufdff\ufe10-\ufefe\uff00-\uffef][\u0300-\u036f\uff9e\uff9f]*')
@functools.lru_cache(200000)
def fold(text):
    text = WIDE.sub(lambda m: U.normalize('NFKC', m[0]), text); out = []
    for c in ''.join(c.lower() for c in U.normalize('NFC', text)).replace('ß', 'ss'):
        if ord(c) in IGN: continue
        if c in DASH: c = '-'
        d = U.normalize('NFD', c); out.append(d[0] if all('\u0300' <= m <= '\u036f' for m in d[1:]) else c)
    return re.sub('[\0\t-\r \x85\xa0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]+', ' ', ''.join(c for c in out if not '\u0300' <= c <= '\u036f').translate(o.LETTERS))
def words(query):
    got = [(a or b) for a, b in re.findall(r'"([^"]*)"?|([^ "][^ ]*)', fold(query))]
    return list(dict.fromkeys(re.sub(r'^#(?=\d)', '', w) for w in got if w.strip()))
def enough(ws):
    all = ''.join(ws); return len(all) > 1 or any(c >= '\u2000' for c in all)
def matches(ws, folded): return bool(ws) and all(re.search(('(?<![0-9])' if w[0] in '0123456789' else '') + re.escape(w) + ('(?![0-9])' if w[-1] in '0123456789' else ''), folded) for w in ws)
def patch():
    """Make search_oracle's audit use these rules."""
    o.fold = fold; o.matches = matches
    o.words = lambda q: (lambda ws: ws if enough(ws) else [])(words(q))
def sampled(known, n=40, seed=1):
    """Like search_oracle's, with one character among the lengths."""
    import random; r, out = random.Random(seed), []; texts = [t for said in known.values() for t in said.values() if t.strip()]
    while texts and len(out) < n:
        t = r.choice(texts); at = r.randrange(len(t)); cut = ' '.join(t[at:at + r.choice((1, 1, 2, 3, 4, 7, 12, 30))].split()).replace('"', ' ').strip()
        if r.random() < .15: cut = '"%s"' % cut
        if enough(words(cut)): out.append(cut)
    return out
def patch_all(): patch(); o.sampled = sampled
import inspect
_src = inspect.getsource(o.audit); _cut = [l for l in _src.splitlines(True) if 'sum(len(w.lstrip' in l]; assert len(_cut) == 1
exec(_src.replace(_cut[0], ''), o.__dict__)   # its own "two characters" rule is the old one
