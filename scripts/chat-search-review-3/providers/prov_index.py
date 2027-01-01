"""prov_index.py <rounds> <kind>...: random life of chats (kind: claude claude:pty codex codex:pty copilot antigravity pi acp opencode): turns, bursts, tools,
kill -9 in a turn, restarts, reverts, rewinds, forks, stops, resumes, turns outside, /clear, /compact, deletes, imports. When it is quiet the index is
checked (idx_check.py), and now and then compared with a fresh one, in content and in answers; each word ever said is searched and must be found just
where the chat has it. SEED=n."""
from search_life_lib import *
import idx_check as ix
import threading, random, collections
R, kinds = int(sys.argv[1]), sys.argv[2:]; SEED = int(os.environ.get('SEED', 1)); rnd = random.Random(SEED)
rig = Rig('index%d-%s' % (SEED, ''.join(k.replace(':', '')[:7] for k in kinds))); live, ever, gone, did, n, lock = [], [], [], collections.Counter(), [0], threading.Lock()
VOC = 'alpha beta gamma delta river stone window garden paper yellow engine winter summer bridge candle forest hammer kitchen lemon mirror'.split()
def W():
    with lock: n[0] += 1; w = 'q' + ''.join('bcdfghjklmnpqrstvwxz'[n[0] // 20 ** i % 20] for i in (2, 1, 0)); ever.append(w); return w
def mine(): r = Rig.__new__(Rig); r.__dict__ = dict(rig.__dict__, ws=None, calls=0); r.connect(); return r
def text(c, slow=0, tools=0, kid=False):
    a, b = W() + 'u', W() + 'a'; ever.extend((a, b)); z = ' '.join(rnd.choices(VOC, k=rnd.choice((3, 900, 2500) if os.environ.get('BIG') else (3, 9, 60))))
    k = 'CHILD %s 0 %s\n' % (a, W()) if kid and c['p'] == 'claude' else ''
    return '%s %s\n%s%s%sSAY %s %s' % (a, z, k, ''.join('TOOL echo t%d\n' % i for i in range(tools)), 'SLOW %s\n' % slow if slow else '', b, z), b
def more(c): return {'transport': c['tr']} if c['tr'] else {}
def add(p, tr, id, **x): c = dict(p=p, tr=tr, id=id, on=True, **x); live.append(c); return c
def new(r, k):
    p, _, tr = k.partition(':'); c = dict(p=p, tr=tr); t, b = text(c); id = r.launch(p, t, **more(c)); add(p, tr, id); r.has(id, b, 40); r.settled(id, 20)
def say(r, c, slow=0, tools=0, wait=True, kid=False):
    t, b = text(c, slow, tools, kid); r.say(c['id'], t)
    if wait: r.has(c['id'], b, 30); r.settled(c['id'], 20)
def users(r, c): return [i for i in r.items(c['id']) if i['kind'] == 'user_message' and re.match(r'q\w{3}u', i['text'])]
def resume(r, c):
    for _ in range(40):
        try: r.launch(c['p'], None, resume=c['id'], **more(c)); break
        except Refused as e:
            if 'already' not in str(e): raise
            time.sleep(.3)
    c['on'] = True; time.sleep(1); r.settled(c['id'], 20)
def outside(r, c):
    t, b = text(c)
    if c['p'] == 'claude':
        f = r.row(c['id']).get('transcript_path'); f and r.outside(os.path.basename(f)[:-6], t)
    else:
        u = users(r, c); fs = [f for f in glob.glob(r.home + '/.codex/sessions/**/*.jsonl', recursive=True) if u and u[-1]['text'][:5] in open(f, errors='replace').read()]
        if fs: th = re.findall(r'[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}', os.path.basename(sorted(fs)[-1]))[0]; subprocess.run(['codex', 'exec', '--dangerously-bypass-approvals-and-sandbox', 'resume', th, t], env=r.env(), cwd=r.project, capture_output=True, timeout=60, stdin=subprocess.DEVNULL)
def act(c, what):
    try:
        r = mine(); p = c['p']
        if what == 'new': new(r, rnd.choice(kinds)); did[what] += 1; return
        if not c['on'] and what not in ('outside', 'delete', 'fork'): resume(r, c); did['resume ' + p] += 1
        if what == 'say': [say(r, c, kid=rnd.random() < .3) for _ in range(rnd.randint(1, 3))]
        elif what == 'burst': [say(r, c, wait=False) if p == 'claude' and not c['tr'] else say(r, c) for _ in range(5 if os.environ.get('BIG') or p != 'claude' or c['tr'] else 45)]; r.settled(c['id'], 30)
        elif what == 'tools': say(r, c, tools=rnd.randint(1, 4))
        elif what == 'steer': say(r, c, slow=2, tools=1, wait=False); time.sleep(.7); say(r, c)
        elif what == 'slow': say(r, c, slow=rnd.choice((2, 4, 6)), tools=rnd.randint(0, 3), wait=False)
        elif what == 'back':
            u = users(r, c)
            if len(u) > 1:
                x = rnd.choice(u[-5:])
                if p == 'codex': r.bus('sessions.revert', {'sessionId': c['id'], 'userMessageId': x.get('uuid') or x.get('message_id')})
                elif c['tr']: r.say(c['id'], '/rewind ' + x['text']); time.sleep(.5); say(r, c)
                else: return
        elif what == 'fork':
            a = {'sessionId': c['id']}; u = users(r, c)
            if rnd.random() < .5 and len(u) > 1: x = rnd.choice(u[1:]); a['atMessageId'] = x.get('uuid') or x.get('message_id')
            f = add(p, '' if p == 'claude' else c['tr'], r.bus('launch.fork', a)['sessionId']); r.settled(f['id'], 20); time.sleep(1); rnd.random() < .6 and say(r, f)
        elif what == 'stop': r.end(c['id'], 15); c['on'] = False
        elif what == 'outside':
            if c['on']: r.end(c['id'], 15); c['on'] = False; time.sleep(.5)
            outside(r, c)
        elif what == 'clear': r.say(c['id'], '/clear'); time.sleep(1.2); say(r, c)
        elif what == 'compact': r.bus('sessions.compact', {'sessionId': c['id']}, timeout=40) if not (p == 'claude' and c['tr']) else r.say(c['id'], '/compact'); time.sleep(1); r.settled(c['id'], 20)
        elif what == 'delete':
            r.end(c['id'], 15); live.remove(c)
            for _ in range(60):
                st, d = r.http('POST', '/sessions/%s/forget' % c['id'])
                if st != 409: break
                time.sleep(.1)
            if st != 200: fail('delete %s %s' % (st, d))
            gone.append(c['id'])
        did[what + ' ' + p] += 1
    except Exception as e: did['refused: %s %s %s' % (what, c and c['p'], str(e)[:70])] += 1
def ops(c):
    l = ['say'] * 4 + ['tools'] * 2 + ['slow'] * 3 + ['stop', 'delete', 'new', 'burst']
    if c['p'] == 'claude': l += ['outside', 'outside', 'fork', 'clear', 'compact'] + ['back'] * (3 if c['tr'] else 0)
    if c['p'] == 'codex': l += ['outside', 'outside', 'fork', 'steer', 'compact', 'back', 'back', 'back', 'back']
    return l
def indexed(wait=40):
    end = time.time() + wait
    while True:
        all, bad = ix.load(rig.root + '/data/chats.db'); behind = {k: v[0] for k, v in all.items() if v[0]['seq'] != v[0]['iseq']}
        if not behind or bad or time.time() > end: return all, bad, behind
        time.sleep(.5)
def quiet():
    """Until nobody wrote into any chat for as long as the index waits."""
    last, since, end = None, time.time(), time.time() + 150
    while time.time() - since < 10.5 and time.time() < end:
        c = sqlite3.connect('file:%s/data/chats.db?mode=ro' % rig.root, uri=True, timeout=30); now = c.execute('select rowid, seq, revision from chats order by 1').fetchall(); c.close()
        if now != last: last, since = now, time.time()
        time.sleep(.5)
def answers(http, w): r = http('GET', '/search?limit=100&q=' + urllib.parse.quote(w))[1]; return {(h['session_id'], h.get('agent_id'), h['item'], h['kind'], h['snippet']) for h in r['results']}, r.get('incomplete')
def search_check(name, sample=None):
    """Every word against what the chats say."""
    chats = {c['id']: {i: o.text_of(x) for i, x in o.chat_items(rig, '/sessions/%s/conversation' % c['id']) if x['kind'] in o.SAID and not x.get('notice')} for c in live}; bad0 = len(BAD)
    for w in sample or ever:
        h, inc = answers(rig.http, w); main = collections.defaultdict(set); [main[x[0]].add(x[2]) for x in h if not x[1]]
        for id in set(x[0] for x in h) - set(chats): fail('%s: %s found in %s%s' % (name, w, id, ', which is deleted' if id in gone else ''))
        for id, items in chats.items():
            want = {i for i, t in items.items() if w in t}
            if main[id] - want: fail('%s: %s found in %s at %s, which the chat does not say: %s' % (name, w, id, main[id] - want, [items.get(i, 'NO ITEM')[:60] for i in main[id] - want]))
            if len(main[id]) < min(3, len(want)): fail('%s: %s missed in %s at %s, incomplete=%s' % (name, w, id, want - main[id], inc))
    return len(BAD) - bad0
def check(name, deep):
    all, bad, behind = indexed(); [fail('%s: %s' % (name, b)) for b in bad]
    if behind: fail('%s: never indexed: %s' % (name, behind))
    line = '%-12s %d chats, %d parts, %d messages indexed' % (name, len(all), sum(v[0]['parts'] for v in all.values()), sum(len(v[2]) for v in all.values()))
    if deep:
        x = search_check(name); f = ix.Fresh(rig.root + '/data', rig.root + '/fresh', os.environ.get('ENG', S + '/bin/r4/release/claudemon'), rig.env())
        try:
            mine_, b1 = ix.load(rig.root + '/data/chats.db'); theirs, b2 = ix.load(f.dst + '/data/chats.db'); d = ix.compare(mine_, theirs); [fail('%s: against a fresh index: %s' % (name, b)) for b in d[:10]]
            words = ever + ['river stone', 'al', 'dow gar', 'yellow', 'alpha beta'] ; diff = [w for w in words if answers(rig.http, w) != answers(f.http, w)]
            if diff: time.sleep(3); diff = [w for w in diff if answers(rig.http, w) != answers(f.http, w)]   # one look may have been on
            if diff: w = diff[0]; a, b = answers(rig.http, w), answers(f.http, w); fail('%s: %d words have other answers with a fresh index, e.g. %r: %s / %s %s' % (name, len(diff), w, list(a[0] - b[0])[:2], list(b[0] - a[0])[:2], (a[1], b[1])))
            line += ', fresh: %d pieces compared, %d words asked' % (sum(len(s) for v in theirs.values() for s in v[2].values()), len(words))
        finally: f.close()
    print(line, '; problems so far', len(BAD), flush=True)
try:
    rig.start(); ts = [threading.Thread(target=lambda k=k: new(mine(), k)) for k in kinds]; [t.start() for t in ts]; [t.join(90) for t in ts]
    for k in range(R):
        cs = rnd.sample(live, min(len(live), rnd.randint(2, 4))); ts = []
        for c in cs: w = rnd.choice(ops(c)); ts.append(threading.Thread(target=act, args=(c, w))); ts[-1].start()
        kill = rnd.random()
        if kill < .45: time.sleep(rnd.random() * 4 + .3)
        [t.join(60) for t in ts] if kill >= .25 else None
        if kill < .35: did['kill -9'] += 1; rig.kill(); [t.join(60) for t in ts]; time.sleep(rnd.choice((0, 1.5, 4))); rig.start()
        elif kill > .95: did['restart'] += 1; rig.stop(); rig.start(); [c.update(on=False) for c in live]
        for c in live: c['on'] = rig.row(c['id']).get('mode') not in ('stopped', None)
        if rnd.random() < .15: rig.http('POST', '/chats/import'); did['import'] += 1
        if rnd.random() < .5: [rig.settled(c['id'], 15) for c in live]; time.sleep(.5); search_check('round %d, at once' % k, rnd.sample(ever, min(12, len(ever))))
        if rnd.random() < .55: [rig.settled(c['id'], 15) for c in live]; quiet(); check('round %d' % k, k % 5 == 4)
    [rig.settled(c['id'], 15) for c in live]; quiet(); check('end', True); rig.kill(); rig.start(); o.until_indexed(rig, 30); check('end, killed', True)
    print('   changes %d:' % sum(v for k, v in did.items() if not k.startswith('refused')), dict(did))
finally: over(rig)
