"""Shared by the scripts here: marks of a chat in raw bytes, and a look at every unused byte of a SQLite file.
Not run by itself. Needs kit/speed on PYTHONPATH."""
import os, re, struct, sqlite3, json, sys, time, collections
BASE_A = 0x20000        # imported chat n says the characters BASE_A+8n .. +7, which nobody else says
LIVE_A, LIVE_B = 0x27000, 0x29000
SKIP = {'.claude', '.codex', '.pi', 'opencode', 'conversations', 'agent', 'pids', 'engine.log'}  # the providers' own files

def word(n): return ''.join(chr(BASE_A + 8 * n + i) for i in range(8))
def live_ab(pid): return LIVE_A + pid % 0x2000, LIVE_B + pid * 31 % 0x1500
def pair(a, b): return (1 << 42 | a << 21 | b).to_bytes(6, 'big')

TEXT = re.compile(rb'(needle|answer)(\d+) \xf0\xa0|toolonly(\d+)"|z(\d+)z\d+-[abc]\d')
CJK = re.compile(rb'\xf0\xa0[\x80-\x9f][\x80-\xbf]')
PAIR = re.compile(rb'\x04[\x40-\x52]')

def files(home):
    for folder, dirs, names in os.walk(home):
        dirs[:] = [d for d in dirs if d not in SKIP]
        for name in names:
            if name not in SKIP: yield os.path.join(folder, name)

def marks(data, live={}):
    """{('chat', n) or ('live', pid): Counter(kind)} of everything recognised in `data`."""
    out = collections.defaultdict(collections.Counter)
    for m in TEXT.finditer(data):
        if m[4]: out['live', int(m[4])]['text'] += 1
        else: out['chat', int(m[2] or m[3])][(m[1] or b'toolonly').decode()] += 1
    for m in CJK.finditer(data):
        out['chat', (ord(m[0].decode()) - BASE_A) // 8]['cjk text'] += 1
    for m in PAIR.finditer(data):
        v = int.from_bytes(data[m.start():m.start() + 6], 'big'); a, b = v >> 21 & 0x1fffff, v & 0x1fffff
        if a < BASE_A + 0x7d0 and (b == a + 1 and a % 8 < 7 or b == 0 and a % 8 == 7): out['chat', (a - BASE_A) // 8]['index pair'] += 1
        elif (a, b) in live: out['live', live[a, b]]['index pair'] += 1
    return out

def scan(home, gone, live={}, only=None):
    """What is left of the chats in `gone` in any file the engine keeps: {file: {chat: kinds}}"""
    left = {}
    for path in files(home):
        if only and not os.path.basename(path).startswith(only): continue
        try: data = open(path, 'rb').read()
        except OSError: continue
        its = {'%s%d' % k: dict(v) for k, v in marks(data, live).items() if k in gone}
        if its: left[os.path.relpath(path, home)] = its
    return left

def varint(b, i):
    v = 0
    for n in range(8):
        v = v << 7 | b[i] & 127; i += 1
        if b[i - 1] < 128: return v, i
    return v << 8 | b[i], i + 1

def unused_of(home, name):
    """`unused` of a copy whose log is written into it."""
    import shutil, tempfile
    with tempfile.TemporaryDirectory(dir=home) as t:
        for end in ('', '-wal'):
            if os.path.exists(home + '/data/' + name + end): shutil.copy(home + '/data/' + name + end, t + '/x' + end)
        c = sqlite3.connect(t + '/x'); c.execute('PRAGMA secure_delete=ON'); c.execute('PRAGMA wal_checkpoint(TRUNCATE)'); c.close()
        return unused(t + '/x')

def unused(path):
    """Every byte of the file that no row uses (gaps, freeblocks, free pages, ends of overflow pages): the pages where
    one is not 0, as [(page, kind, sample)], and how many pages. The file must have no log beside it."""
    d = open(path, 'rb').read(); size = struct.unpack('>H', d[16:18])[0] or 65536; n = len(d) // size
    usable = size - d[20]; first_free = struct.unpack('>I', d[32:36])[0]; ends = {}
    page = lambda p: d[(p - 1) * size:p * size]
    bad, seen = [], set()
    c = sqlite3.connect('file:%s?mode=ro&immutable=1' % path, uri=True)
    roots = [r[0] for r in c.execute('SELECT rootpage FROM sqlite_master WHERE rootpage>0')] + [1]
    def note(p, kind, b):
        b = bytes(b).rstrip(b'\0')
        if len(b) % 2: b += b'\0'
        if kind == 'gap' and all(8 <= int.from_bytes(b[i:i + 2], 'big') < size for i in range(0, len(b), 2)): return   # old cell pointers: numbers
        b = b.strip(b'\0')
        if b: bad.append((p, kind, len(b), b[:60]))
    stack = list(roots)
    while stack:
        p = stack.pop()
        if p in seen or not 0 < p <= n: continue
        seen.add(p); b = page(p); h = 100 if p == 1 else 0; t = b[h]
        if t not in (2, 5, 10, 13): bad.append((p, 'type', 0, b[:20])); continue
        cells = struct.unpack('>H', b[h + 3:h + 5])[0]; top = struct.unpack('>H', b[h + 5:h + 7])[0] or 65536
        hs = 12 if t in (2, 5) else 8
        note(p, 'gap', b[h + hs + 2 * cells:top])
        f = struct.unpack('>H', b[h + 1:h + 3])[0]
        while f:
            nxt, ln = struct.unpack('>HH', b[f:f + 4]); note(p, 'freeblock', b[f + 4:f + ln]); f = nxt
        if hs == 12: stack.append(struct.unpack('>I', b[h + 8:h + 12])[0])
        for i in range(cells):
            at = struct.unpack('>H', b[h + hs + 2 * i:h + hs + 2 * i + 2])[0]
            if hs == 12: stack.append(struct.unpack('>I', b[at:at + 4])[0]); at += 4
            if t == 5: continue
            ln, at = varint(b, at)
            if t == 13: _, at = varint(b, at)
            mx = usable - 35 if t == 13 else (usable - 12) * 64 // 255 - 23
            if ln <= mx: continue
            mn = (usable - 12) * 32 // 255 - 23; k = mn + (ln - mn) % (usable - 4); local = k if k <= mx else mn
            o = struct.unpack('>I', b[at + local:at + local + 4])[0]; rest = ln - local
            while o and rest > 0:
                seen.add(o); ob = page(o); use = min(rest, usable - 4); rest -= use
                if not rest: note(o, 'overflow end', ob[4 + use:])
                o = struct.unpack('>I', ob[:4])[0]
    free, t = 0, first_free
    while 0 < t <= n and t not in seen:
        b = page(t); nxt, k = struct.unpack('>II', b[:8]); seen.add(t); free += 1
        note(t, 'free trunk', b[8 + 4 * k:])
        for i in range(min(k, usable // 4 - 2)):
            leaf = struct.unpack('>I', b[8 + 4 * i:12 + 4 * i])[0]; seen.add(leaf); free += 1; note(leaf, 'free page', page(leaf))
        t = nxt
    ptr = set(range(2, n + 1, usable // 5 + 1)) if struct.unpack('>I', d[52:56])[0] else set()
    orphans = [p for p in range(1, n + 1) if p not in seen and p not in ptr]
    for p in orphans: note(p, 'page of nobody', page(p))
    return dict(pages=n, free=free, orphans=len(orphans), dirty=len(bad), kinds=dict(collections.Counter(b[1] for b in bad)), sample=[(b[0], b[1], b[2], repr(b[3])) for b in bad[:3]])

def version(path):
    d = open(path, 'rb').read(100); return struct.unpack('>I', d[96:100])[0]

