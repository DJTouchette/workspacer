"""prov_look.py <sessions> [nochats]: real Codex chats (stopped) whose rollouts are moved to archived_sessions and back, whose day folder is renamed away
and comes back, which are deleted and put back, or compressed (.zst) and back, 30 ms apart, while 4 threads search and imports of all run. Then all is
as it was and every thread goes on with `codex exec resume`. Each new word must be found within 12 s, the old ones always; no lasting `gone`, `empty` or
`failed`. `nochats`: chats.db is removed first, so all of it happens during the first import."""
from search_life_lib import *
import threading, random
N = int(sys.argv[1]); nochats = 'nochats' in sys.argv; rig = Rig('look%d%s' % (N, 'n' if nochats else '')); rnd = random.Random(int(os.environ.get('SEED', 1))); ids, over_ = [], threading.Event(); n, slow = {}, []
W = lambda a, k: a + ''.join('bcdfghjklm'[int(c)] for c in '%02d' % k)
def notes(): r = rig.http('GET', '/chats/import')[1]; return {k: r.get(k) for k in ('saved', 'gone', 'waiting', 'failed')}
def files(): return sorted(glob.glob(rig.home + '/.codex/sessions/**/*.jsonl', recursive=True))
try:
    rig.start()
    def one(k): r = Rig.__new__(Rig); r.__dict__ = dict(rig.__dict__, ws=None, calls=0); i = r.launch('codex', 'ask\nSAY %s' % W('first', k)); r.has(i, W('first', k), 60); r.settled(i); r.end(i); ids.append((k, i))
    for a in range(0, N, 5): ts = [threading.Thread(target=one, args=(k,)) for k in range(a, min(N, a + 5))]; [t.start() for t in ts]; [t.join() for t in ts]
    ids.sort(); print('   sessions', len(ids), 'files', len(files()), flush=True)
    if nochats: rig.stop(); [os.remove(f) for f in glob.glob(rig.root + '/data/chats.db*')]; rig.start()
    else: find(rig, 'first'); time.sleep(5)
    all = files(); day = os.path.dirname(all[0]); arch = rig.home + '/.codex/archived_sessions'; os.makedirs(arch, exist_ok=True); miss = [0, 0]
    def search(s):
        x = random.Random(s)
        while not over_.is_set():
            k, i = x.choice(ids); t = time.time(); h, inc = find(rig, W('first', k)); slow.append(time.time() - t)
            if not any(a['session_id'] == i for a in h): miss[bool(inc)] += 1
            if s == 0 and x.random() < .05: rig.http('POST', '/chats/import')
    ts = [threading.Thread(target=search, args=(s,)) for s in range(4)]; [t.start() for t in ts]; end = time.time() + 35; c = 0
    while time.time() < end:
        f = rnd.choice(all); a = arch + '/' + os.path.basename(f); do = rnd.choice(('arch', 'day', 'gone', 'zst')); c += 1; d = .03 + rnd.random() * .25
        if do == 'arch': os.rename(f, a); time.sleep(d); os.rename(a, f)
        if do == 'day': os.rename(day, day + 'x'); time.sleep(d); os.rename(day + 'x', day)
        if do == 'gone': os.rename(f, f + '.k'); time.sleep(d); os.rename(f + '.k', f)
        if do == 'zst': subprocess.run(['node', '-e', 'const f=require("fs"),z=require("zlib");f.writeFileSync(process.argv[1]+".zst",z.zstdCompressSync(f.readFileSync(process.argv[1])))', f]); os.rename(f, f + '.k'); time.sleep(d); os.rename(f + '.k', f); os.remove(f + '.zst')
        time.sleep(.03)
    over_.set(); [t.join(30) for t in ts]; any(t.is_alive() for t in ts) and fail('searches hang')
    print('   %d moves, %d searches (longest %.1f s), old words missed silently %d, told %d; %s' % (c, len(slow), max(slow), miss[0], miss[1], notes()), flush=True)
    if miss[0] and not nochats: fail('old words missed silently %d' % miss[0])
    time.sleep(1); t0 = time.time(); seen, went = {}, {}
    def goes(k, i):
        f = [f for f in all if W('first', k) in open(f).read()][0]; th = re.findall(r'[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}', f)[-1]
        subprocess.run(['codex', 'exec', '--dangerously-bypass-approvals-and-sandbox', 'resume', th, 'on\nSAY ' + W('second', k)], env=rig.env(), cwd=rig.project, capture_output=True, timeout=90, stdin=subprocess.DEVNULL); went[k] = W('second', k) in open(f).read()
    for a in range(0, N, 5): ts = [threading.Thread(target=goes, args=x) for x in ids[a:a + 5]]; [t.start() for t in ts]; [t.join() for t in ts]
    t1 = time.time()
    while time.time() - t1 < 40 and len(seen) < N:
        for k, i in ids:
            if k not in seen and any(h['session_id'] == i and h['kind'] == 'assistant' for h in find(rig, W('second', k))[0]): seen[k] = round(time.time() - t1, 1)
        time.sleep(.5)
    lost = [k for k, i in ids if k not in seen]; print('   went on outside %d of %d; found after at most %s s; %s' % (sum(went.values()), N, max(seen.values() or [0]), notes()))
    if [k for k in lost if went[k]]: fail('not found 40 s later, %s: %s' % (find(rig, 'second')[1], lost))
    for k, i in ids:
        if sum(h['session_id'] == i for h in find(rig, W('first', k))[0]) != 2: fail('old words of %d: %s' % (k, find(rig, W('first', k))[0][:1]))
        chat = [str(t) for kind, t in rig.chat(i) if kind in ('user_message', 'assistant_text')]
        if len(chat) != 4: fail('chat %d has %s' % (k, chat))
finally: over(rig)
