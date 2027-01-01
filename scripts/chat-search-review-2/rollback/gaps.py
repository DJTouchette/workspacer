"""Text of chats that an older engine (SQLite 3.46) deleted, in the raw files: after it, and after head ran on them. Chats that grow word by word side by side, and (not for main) chats deleted while the import adds others.
   gaps.py OLD [runs] [streamed|importing] [first seed]      source kit/env.sh first"""
import sys, states
from lib import *
old = sys.argv[1]; runs = int(sys.argv[2]) if len(sys.argv) > 2 else 3


def then_head(home, codes, label):
    def n(): return {f: len(w) for f, w in raw_has(home, codes).items()}
    a = n(); e = Engine('head', home); e.until(lambda: behind(home) == 0, 40); time.sleep(20); b = n()
    hits = [c for c in codes[:60] if e.search(c)['results']]; e.stop(); c = n(); e = Engine('head', home); time.sleep(8); e.stop(); d = n()
    print('%-5s %s: %d words of deleted chats; in the files after %s: %s; while head runs: %s; stopped: %s; after another start: %s; found by search: %s' % ('FAIL' if d or hits else 'ok', label, len(codes), old, a, b, c, d, hits), flush=True)
    if d:
        f, w = next(iter(raw_has(home, codes).items())); data = open(home + '/data/' + f, 'rb').read(); at = data.find(w[0].encode()); print('      example in %s, page %d: %r' % (f, at // 4096 + 1, data[max(0, at - 30):at + 90]))


def streamed(k):
    home = '%s/gaps-%s-%d' % (ROOT, old, k); shutil.rmtree(home, ignore_errors=True); os.makedirs(home); e = Engine('head', home); time.sleep(1); e.stop()
    e = Engine(old, home, env={'WORDS': '250'}); gone = []
    for turn in range(3):
        now = []
        for n in range(10):
            id, c = str(uuid.uuid4()), code(); kind = ['copilot', 'opencode', 'pi', 'acp', 'antigravity'][n % 5] if old == 'main' else ['claude', 'codex', 'opencode', 'pi', 'copilot'][n % 5]
            e.launch(kind, id, 'please zu%s now' % c); now.append([id, [c]])
        for _ in range(2):
            time.sleep(7)
            for s in now: c = code(); e.say(s[0], 'please zu%s now' % c); s[1].append(c)
        time.sleep(9)
        for s in now: e.get('/sessions/%s/signal' % s[0], {'signal': 'SIGTERM'})
        e.until(lambda: all(e.mode(s[0]) in ('stopped', None) for s in now), 20)
        for s in random.sample(now, 5):
            if e.get('/sessions/%s/forget' % s[0], {})[0] == 200: gone += s[1]
    time.sleep(3); e.stop(); then_head(home, gone, 'streamed %d' % k); kill_all(home); shutil.rmtree(home)


def importing(k):
    home = states.copy(states.FILES, 'gapsi-%s-%d' % (old, k)); names = states.needles(home); order = [r[0] for r in db(home, 'state.db').execute('SELECT id FROM sessions ORDER BY last_event_at DESC')]
    e = Engine(old, home); e.search('session'); done = []; count = lambda: db(home).execute('SELECT COUNT(DISTINCT session_id) FROM chats').fetchone()[0]
    while len(done) < 40 and time.time() - e.t0 < 40:
        n = count()
        for at in (n + 1, n, max(0, n - 2)):
            if n and at < len(order) and order[at] not in done: e.get('/sessions/%s/forget' % order[at], {}); done.append(order[at])
        time.sleep(.01)
    time.sleep(5); e.stop(); then_head(home, ['needle%d ' % names[s] for s in done if s in names], 'deleted during an import %d' % k); kill_all(home); shutil.rmtree(home)


what = sys.argv[3] if len(sys.argv) > 3 else 'both'; first = int(sys.argv[4]) if len(sys.argv) > 4 else 0
for k in range(first, first + runs):
    random.seed(k)
    if what in ('both', 'streamed'): streamed(k)
    if what in ('both', 'importing') and old != 'main': importing(k)
