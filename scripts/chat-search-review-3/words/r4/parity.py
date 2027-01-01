"""search_text.rs, m-next/js/search.js and the docs' rules (oracle2.py) on the same random queries and texts.
python3 parity.py [cases] [seed]   (needs the harness in parity/ built to $S/tgt/words)"""
import json, os, random, subprocess, sys
S = '/tmp/claude-0/s/685939380405/scratchpad'; sys.path.insert(0, S + '/kit')
import oracle2 as O
N, R = int(sys.argv[1]) if len(sys.argv) > 1 else 20000, random.Random(int(sys.argv[2]) if len(sys.argv) > 2 else 1)
BITS = ['a', 'b', 'Z', '1', '2', '0', ' ', ' ', '-', '#', '"', '\'', '.', '\n', '\0', '\t', '猫', '犬', '東京', '𠮷', '𩸽', 'の', 'ガ', 'カ\u3099', 'ｶﾞ', 'ﾊﾟ', 'ー', '〜', '한', '\u1112\u1161\u11ab', '\u1100', '🎉', '👍', '👍🏽', '👩\u200d👩\u200d👧', '❤', '❤\ufe0f', '🇨🇦', '🇺🇸', '1\ufe0f\u20e3', '🏴\U000e0067\U000e0062\U000e007f',
        'é', 'e\u0301', 'o\u0302\u0323', 'ß', 'ẞ', 'İ', 'ı', 'ø', 'ς', 'Σ', 'ΟΔΟΣ', 'й', 'и\u0306', 'ก', 'กำ', 'ที่', 'हिन्दी', 'क्', 'عربي', 'لا', 'ﻻ', 'שָׁלוֹם', '־', '\u2011', '\u2010', '–', '—', '−', '\uff0d', '\ufe58', '\u00ad', '\u200b', '\u200d', '\u2060', '\ufeff', '\u200e', '\u202b', '“', '”', '„', '‘', '’', '\u00a0', '\u3000', '\u202f', '\u2028', '\x85', '…', '№', '™', '©', '½', '²', 'ﬁ', 'ﬃ', 'Ａ', '１', '＃', '\u0345', '\u034f', '\u180e', '\u3099', '\u0378', 'ǆ', 'ᾳ', 'K', 'Å', '١', '１２', '\x1c', '\x1f', '\u115f', '\u3164', '\ufffd', '\ufdfa']
text = lambda n: ''.join(R.choice(BITS) for _ in range(R.randint(1, n)))
cases = []
for _ in range(N):
    t = text(R.choice((3, 12, 60)))
    if R.random() < .7:
        a = R.randrange(len(t)); q = t[a:a + R.choice((1, 1, 2, 3, 6))]
        if R.random() < .3: q = '"%s"' % q
    else: q = text(3)
    q = q.strip('\0 \n\t\x85\xa0\u3000\u202f\u2028'); cases.append({'q': q, 't': t})
inp = '\n'.join(map(json.dumps, cases)).encode()
run = lambda *a: [json.loads(l) for l in subprocess.run(a, input=inp, stdout=subprocess.PIPE, check=True).stdout.decode().splitlines()]
rust, js = run(S + '/tgt/words4/debug/parity'), run('/opt/node22/bin/node', S + '/out3/words/r4/parity.mjs', S + '/w/r4/services/hub-rs/assets/web/m-next/js/search.js')
tally = {}
def note(what, *more):
    l = tally.setdefault(what, [0, []]); l[0] += 1
    if len(l[1]) < 4: l[1].append(more)
for c, r, j in zip(cases, rust, js):
    for k in ('enough', 'words', 'all', 'places', 'fold'):
        if r[k] != j[k]: note('rust/js ' + k, c, r[k], j[k]); break
    if r['intext'] != r['all']: note('all_in_text differs from search', c, r['words'], r['all'], r['intext'])
    if not j['whole']: note('js marked() loses text', c)
    if r['all'] and not r['places']: note('matches but nothing marked', c)
    ws = O.words(c['q'])
    if ws != r['words']: note('rust/docs words', c, r['words'], ws)
    elif O.matches(ws, O.fold(c['t'])) != r['all']: note('rust/docs match', c, r['words'], r['fold'], O.fold(c['t']))
print(N, 'cases,', sum(r['all'] for r in rust), 'match,', sum(1 for c in cases if len(c['q']) == 1), 'of one character')
for k, (n, ex) in tally.items():
    print(k, n)
    for e in ex: print('   ', *map(ascii, e))
