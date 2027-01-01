#!/usr/bin/env python3
"""One 512-byte sector in each of some leaf pages of search_index is lost (zeros, or random): found out, or silent misses?
  sectors.py ENGINE HOME PAGES zero|random SEED"""
from breaklib import *
engine, base, n, how, seed = sys.argv[1:]; rng = random.Random(int(seed)); home = os.path.abspath(base) + '-sec%d' % os.getpid(); env = copy(base, home)
size, got = pages(home, 'search_index', 'leaf', int(n), rng)
with open(home + '/data/chats.db', 'r+b') as f:
    for p in got: f.seek((p - 1) * size + 512 * rng.randrange(1, 8)); f.write(b'\0' * 512 if how == 'zero' else rng.randbytes(512))
e = Engine(engine, home, env); out = []
for turn in range(2):
    miss, silent = [], []
    for k in range(130):
        for w in ('needle%d' % k, 'answer%d' % k, word(k)[:4], word(k)[3:7]):
            r = e.search(w)[2]
            if not any(True for h in r.get('results', []) if True):
                miss.append(w); (silent.append(w) if not r.get('incomplete') else None)
    out.append(dict(missed=len(miss), SILENT=len(silent), example=silent[:3])); time.sleep(8)
say(pages=len(got), how=how, rounds=out, noticed='made anew' in open(home + '/engine.log').read(), integrity=str(integrity(home))[:120]); e.stop(); shutil.rmtree(home)
