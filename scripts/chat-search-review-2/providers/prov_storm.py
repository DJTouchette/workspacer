"""prov_storm.py [seconds] [sessions]: sessions with subagents (Claude stream and terminal, Antigravity stand-in, two Codex) answer one turn
after the other while three threads search every 100 ms and imports of all run; now and then one is stopped and resumed, or stopped and
deleted, with searches at the same moment. Then each chat is compared with what was asked and answered: all, in order, once; and each
search of a finished turn finds it. ENGINE=1: the release engine alone (no hub, no terminals, no Codex), for many more searches."""
from search_life_lib import *
import threading, random, collections
secs = float(sys.argv[1]) if len(sys.argv) > 1 else 50; N = int(sys.argv[2]) if len(sys.argv) > 2 else 22
rig = Rig('storm' + os.environ.get('SEED', '')); said, kids, deleted, told, slow = {}, {}, [], collections.Counter(), []; over_ = threading.Event(); trouble = []
if os.environ.get('ENGINE'):
    class E(Rig):
        def start(self):
            self.serve = subprocess.Popen([S + '/bin/%s/release/claudemon' % os.environ.get('BINV', 'head'), 'serve', '--hook-port', str(self.hook), '--api-port', str(self.api), '--db-path', self.root + '/data/state.db'], env=self.env(), cwd=self.root, stdout=open(self.root + '/serve.log', 'a'), stderr=subprocess.STDOUT, start_new_session=True)
            for _ in range(200):
                try: self.http('GET', '/health'); return
                except OSError: time.sleep(.1)
        def launch(self, p, m=None, resume=None, **more):
            for _ in range(60):
                try: return super().launch(p, m, resume=resume, engine=True, bin=CLAUDE if p == 'claude' else HERE + '/handoff_agent.py', transport='stream')
                except Refused as e:
                    if _ == 59: raise
                    time.sleep(.2)
        def say(self, id, text):
            st, r = self.http('POST', '/sessions/%s/message' % id, {'text': text})
            if st >= 300: raise Refused('say %s %s' % (st, r))
        def end(self, id, wait=30):
            self.http('POST', '/sessions/%s/signal' % id, {'signal': 'SIGTERM'}); end = time.time() + wait
            while time.time() < end and self.row(id).get('mode', 'stopped') != 'stopped': time.sleep(.05)
    rig.__class__ = E
def mine(): r = rig.__class__.__new__(rig.__class__); r.__dict__ = dict(rig.__dict__, ws=None, calls=0); return r
def W(k, n): return 'w' + ''.join('bcdfghjklm'[int(c)] for c in '%02d%03d' % (k, n))
def again(r, *a, **m):
    for n in range(40):   # refused while the one before still ends
        try: return r.launch(*a, **m)
        except Refused as e:
            if 'already active' not in str(e) or n == 39: raise
            time.sleep(.3)
def work(k):
    r, rnd = mine(), random.Random(k * 7 + int(os.environ.get('SEED') or 0)); kind = ('claude', {}) if k % 4 < 2 or os.environ.get('ENGINE') else ('claude', {'transport': 'pty'}) if k % 4 == 2 else ('antigravity', {}) if k > 8 else ('codex', {})
    n, id = 0, None
    def msg(n): return 'ask %s\n%sSLOW %.1f\nSAY %s one two three four' % (W(k, n), 'CHILD%s k%d-%d 0.2 kid%s\n' % (rnd.choice(('', 'BG')), k, n, W(k, n)) if kind[0] == 'claude' else '', rnd.random(), W(k, n))
    def went(n):
        if not r.has(id, W(k, n) + ' one two three four', 40): trouble.append('no answer to %d of %d (%s %s): %s' % (n, k, kind, id, r.row(id).get('mode')))
        r.settled(id, 20); said[id].append(n); kids[id] = kind[0] == 'claude'
    try:
        id = r.launch(kind[0], msg(0), **kind[1]); said[id] = []; went(0)
        while not over_.is_set():
            n += 1; x = rnd.random()
            if x < .12: r.end(id); again(r, kind[0], msg(n), resume=id, **kind[1]); went(n)
            elif x < .16 and n > 2 and len(deleted) < N // 4:
                r.end(id); ws = [W(k, m) for m in said.pop(id)]
                for _ in range(60):
                    st, d = r.http('POST', '/sessions/%s/forget' % id)
                    if st != 409: break
                    time.sleep(.05)
                if st != 200: trouble.append('delete %s %s' % (st, d))
                deleted.append((id, ws)); id = r.launch(kind[0], msg(n), **kind[1]); said[id] = []; went(n)
            else: r.say(id, msg(n)); went(n)
    except Exception as e: trouble.append('worker %d %s: %r' % (k, kind, e))
def search(s):
    r, rnd = mine(), random.Random(s); c = 0
    while not over_.is_set():
        t = time.time(); all = [(i, k_, list(v)) for k_, (i, v) in enumerate(list(said.items())) if v]
        if not all: time.sleep(.2); continue
        id, _, ns = rnd.choice(all); w = None
        try:
            chat = [str(x) for kind, x in r.chat(id) if kind == 'assistant_text'] if c % 5 == 0 else None
            if chat: w = rnd.choice(chat[-3:]).split()[0]; h, inc = find(r, w)
            else: h, inc = find(r, rnd.choice(('three four', 'kidw', 'ask w', 'one')))
            if w and not any(x['session_id'] == id for x in h) and id in said: trouble.append('search: %s of %s not found, incomplete=%s' % (w, id, inc))
            if w and len({(x['session_id'], x.get('agent_id'), x['item']) for x in h}) != len(h): trouble.append('double hits')
            told[bool(inc)] += 1
        except Exception as e: trouble.append('search %r' % e)
        c += 1; d = time.time() - t; slow.append(d); time.sleep(max(0, .1 - d))
        if s == 0 and c % 60 == 0: r.http('POST', '/chats/import')
try:
    rig.start(); ts = [threading.Thread(target=work, args=(k,)) for k in range(N)] + [threading.Thread(target=search, args=(s,)) for s in range(3)]
    for t in ts: t.start(); time.sleep(.15)
    time.sleep(secs); over_.set(); [t.join(70) for t in ts]
    if any(t.is_alive() for t in ts): fail('%d threads hang' % sum(t.is_alive() for t in ts))
    slow.sort(); print('   %d turns, %d sessions, %d deleted; %d searches, %s said incomplete; median %.2f s, longest %.1f s' % (sum(map(len, said.values())), len(said), len(deleted), len(slow), told[True], slow[len(slow) // 2], slow[-1]), flush=True)
    for t in dict.fromkeys(trouble): fail(t)
    def compare(phase):
        for id, ns in list(said.items()):
            k = None; chat = [(kind, str(t)) for kind, t in rig.chat(id) if kind in ('user_message', 'assistant_text')]
            words = [re.search(r'w[bcdfghjklm]{5}', t) for _, t in chat]; got = [(c[0][:4], w.group(0) if w else c[1][:30]) for c, w in zip(chat, words)]
            pre = next(w.group(0)[:3] for w in words if w); num = lambda n: pre + ''.join('bcdfghjklm'[int(c)] for c in '%03d' % n)
            want = [(u, num(n)) for n in ns for u in ('user', 'assi')]
            if got != want:
                lost = [w for w in want if w not in got]; more = [g for g, c in collections.Counter(got).items() if c > 1]
                fail('%s: chat %s (%s): %d of %d; lost %s double %s, strange %s, out of order %s' % (phase, id, named(rig, id)[0], len(got), len(want), lost[:4], more[:4], [g for g in got if g not in want][:3], not lost and not more))
        miss = [w for id, ns in said.items() for n in ns[-4:] for w in [None]]
        for id, ns in said.items():
            if not ns: continue
            pre = next((re.search(r'w[bcdfghjklm]{5}', str(t)).group(0)[:3] for kind, t in rig.chat(id) if kind == 'user_message'), None)
            for n in random.sample(ns, min(4, len(ns))):
                w = pre + ''.join('bcdfghjklm'[int(c)] for c in '%03d' % n); h = strict(rig, phase, w)
                if sum(x['session_id'] == id and not x.get('agent_id') for x in h) != 2: fail('%s: %s: %d hits' % (phase, w, len(h)))
                if kids.get(id) and not any(x.get('agent_id') and x['kind'] == 'assistant' for x in find(rig, 'kid' + w)[0]): fail('%s: kid%s not found (%s)' % (phase, w, find(rig, 'kid' + w)[1]))
        for id, ws in deleted:
            for w in ws:
                for x in (w, 'kid' + w):
                    if find(rig, x)[0]: fail('%s: deleted %s found' % (phase, x))
        print('   compared:', phase, flush=True)
    time.sleep(3); quiet = []
    for _ in range(12): t = time.time(); i = find(rig, 'three four')[1]; quiet.append((round(time.time() - t, 2), bool(i))); time.sleep(.7)
    print('   at rest, %d running: (s, incomplete)' % sum(rig.row(i).get('mode') != 'stopped' for i in said), quiet, os.getloadavg(), flush=True)
    compare('at rest'); rig.kill(); rig.start(); compare('killed'); rig.http('POST', '/chats/import'); time.sleep(5); compare('import')
finally: over(rig)
