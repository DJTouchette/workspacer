#!/usr/bin/env python3
"""Run an engine on a data folder and measure it (Linux).

  bench.py BIN HOME COMMAND [options]

  init                  start on HOME until it is ready, stop
  index                 start, sample until everything is in the index
  search [--n 20]       time searches, one at a time and four at once
  first [--cold]        the first search after a start (--cold: nothing in the page cache; root)
  long                  the longest chat: open, search, and five messages 13 s apart
  load [--agents 8] [--seconds 60] [--no-search]
                        time searches, pages and opens while agents write, and
                        what each item costs the engine (WKS_SHIM: path to wks-shim)
A claudemon of any version; what it does not have is left out.
"""
import argparse, concurrent.futures as cf, json, os, shutil, signal, socket, sqlite3, statistics, subprocess, sys, threading, time, urllib.error, urllib.parse, urllib.request, uuid

HERE = os.path.dirname(os.path.abspath(__file__))


class Engine:
    def __init__(self, binary, home, env=None, prefix=()):
        self.home = os.path.abspath(home)
        os.makedirs(self.home + '/data', exist_ok=True)
        self.log = self.home + '/engine.log'
        before = os.path.getsize(self.log) if os.path.exists(self.log) else 0
        out = open(self.log, 'ab')
        with socket.socket() as s:
            s.bind(('127.0.0.1', 0))
            hook = s.getsockname()[1]
        keep = {k: v for k, v in os.environ.items() if not k.startswith(('CLAUDE', 'ANTHROPIC', 'CODEX'))}
        if "WKS_SHIM" in os.environ:
            keep["WORKSPACER_SHIM_BIN"] = os.environ["WKS_SHIM"]
        keep.update(HOME=self.home, WORKSPACER_USAGE_POLL_ON_BOOT='0', WKS_CLAUDE_BIN=self.home + '/no-claude', RUST_LOG='claudemon=info', NO_COLOR='1',
                    **(env or {}))
        self.started = time.time()
        self.p = subprocess.Popen([*prefix, os.path.abspath(binary), 'serve', '--hook-port', str(hook), '--api-port', '0', '--db-path', self.home + '/data/state.db'],
                                  env=keep, stdout=out, stderr=out, cwd=self.home)
        self.base = None
        while not self.base:
            text = open(self.log, 'rb').read()[before:].decode(errors='replace')
            if 'api_addr=' in text:
                self.base = 'http://' + text.split('api_addr=')[1].split()[0]
            elif self.p.poll() is not None:
                raise SystemExit('engine stopped: ' + text[-3000:])
            elif time.time() - self.started > 120:
                raise SystemExit('engine does not listen: ' + text[-3000:])
            time.sleep(.01)
        while True:
            try:
                self.problem = self.raw('/health')[1].get('x-workspacer-chats')
                break
            except OSError:
                time.sleep(.01)
        self.ready = time.time() - self.started

    def raw(self, path, body=None, timeout=120):
        data = None if body is None else json.dumps(body).encode()
        request = urllib.request.Request(self.base + path, data, {'content-type': 'application/json'})
        try:
            with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(request, timeout=timeout) as r:
                return r.status, r.headers, r.read()
        except urllib.error.HTTPError as e:
            return e.code, e.headers, e.read()

    def get(self, path, body=None):
        status, _, data = self.raw(path, body)
        try:
            return status, json.loads(data)
        except ValueError:
            return status, data.decode(errors='replace')

    def search(self, words, **more):
        t = time.time()
        status, reply = self.get('/search?' + urllib.parse.urlencode({'q': words, **more}))
        return (time.time() - t) * 1000, status, reply

    def mem(self):
        out = {}
        for line in open('/proc/%d/smaps_rollup' % self.p.pid):
            if line.startswith(('Rss', 'Anonymous', 'Pss_Anon')):
                out[line.split(':')[0]] = round(int(line.split()[1]) / 1024, 1)
        return out

    def cpu(self):
        f = open('/proc/%d/stat' % self.p.pid).read().rsplit(')', 1)[1].split()
        return (int(f[11]) + int(f[12])) / os.sysconf('SC_CLK_TCK')

    def written(self):
        io = dict(line.split(': ') for line in open('/proc/%d/io' % self.p.pid).read().splitlines())
        return int(io['write_bytes'])

    def kill(self):
        self.p.kill()
        self.p.wait()

    def stop(self):
        t = time.time()
        self.p.send_signal(signal.SIGTERM)
        try:
            self.p.wait(30)
        except subprocess.TimeoutExpired:
            self.kill()
        return time.time() - t


def db(home):
    return sqlite3.connect('file:%s/data/chats.db?mode=ro' % home, uri=True, timeout=30)


def index_state(home):
    c = db(home)
    try:
        return dict(chats=c.execute('SELECT COUNT(*) FROM chats').fetchone()[0],
                    behind=c.execute('SELECT COUNT(*) FROM chats c LEFT JOIN search_chats s ON s.chat=c.rowid WHERE s.seq IS NOT c.seq').fetchone()[0],
                    parts=c.execute('SELECT COUNT(*) FROM search_parts').fetchone()[0])
    except sqlite3.DatabaseError as e:
        return {'error': str(e)}
    finally:
        c.close()


def sizes(home):
    return {n: os.path.getsize('%s/data/%s' % (home, n)) for n in ('chats.db', 'chats.db-wal', 'state.db') if os.path.exists('%s/data/%s' % (home, n))}


def spread(ms):
    ms = sorted(ms)
    if not ms:
        return {}
    return dict(n=len(ms), p50=round(statistics.median(ms), 1), p95=round(ms[int(len(ms) * .95)], 1), max=round(ms[-1], 1))


QUERIES = ['needle1500', 'answer7', 'the', 'session', 'flaky test', 'chat store index', 'ab', 'zzqxv', '検索', 'strasse', 'src/store', 'needle needle3', 'a very long query that somebody pasted from a message with many words in it']


def timings(e, n, threads=1):
    out = {}
    for q in QUERIES:
        with cf.ThreadPoolExecutor(threads) as pool:
            got = list(pool.map(lambda _: e.search(q), range(n)))
        last = got[-1][2]
        out[q] = dict(spread([g[0] for g in got]), status=got[-1][1], hits=len(last.get('results', [])) if isinstance(last, dict) else last, incomplete=last.get('incomplete') if isinstance(last, dict) else None)
    return out


def main():
    p = argparse.ArgumentParser()
    p.add_argument('bin'), p.add_argument('home'), p.add_argument('command')
    p.add_argument('--n', type=int, default=20)
    p.add_argument('--agents', type=int, default=8)
    p.add_argument('--seconds', type=int, default=60)
    p.add_argument('--cold', action='store_true')
    p.add_argument('--no-search', action='store_true')
    p.add_argument('--timeout', type=int, default=3600)
    a = p.parse_args()
    before = sizes(a.home) if os.path.exists(a.home + '/data') else {}
    if a.cold:
        os.sync()
        open('/proc/sys/vm/drop_caches', 'w').write('3')
    e = Engine(a.bin, a.home)
    say = lambda **kw: print(json.dumps(kw, ensure_ascii=False), flush=True)
    say(ready_s=round(e.ready, 2), problem=e.problem, mem=e.mem(), before=before)
    try:
        globals()['do_' + a.command](e, a, say)
    finally:
        say(stop_s=round(e.stop(), 2), after=sizes(a.home))


def do_init(e, a, say):
    time.sleep(1)


def do_index(e, a, say):
    sid = db(a.home).execute('SELECT session_id FROM chats ORDER BY updated_at DESC LIMIT 1').fetchone()[0]
    started, peak, lat, n = time.time(), 0, {'health': [], 'open': [], 'history': [], 'search': []}, 0
    while time.time() - started < a.timeout:
        peak = max(peak, e.mem()['Anonymous'])
        for name, path in (('health', '/health'), ('open', '/sessions/%s/conversation?limit=200' % sid), ('history', '/history?limit=50'), ('search', '/search?q=session')):
            t = time.time()
            e.raw(path)
            lat[name].append((time.time() - t) * 1000)
        n += 1
        if n % 20 == 0:
            s = index_state(a.home)
            if n % 200 == 0:
                say(at=round(time.time() - started, 1), **s, mem=e.mem(), cpu=e.cpu())
            if s.get('behind') == 0 or ('error' in s and time.time() - started > 30):
                break
        time.sleep(.05)
    say(indexed_s=round(time.time() - e.started, 1), cpu_s=e.cpu(), peak_anon_mb=peak, mem=e.mem(), written_mb=round(e.written() / 1e6), state=index_state(a.home), **{k: spread(v) for k, v in lat.items()})
    time.sleep(15)
    say(idle_mem=e.mem(), cpu_s=e.cpu())


def do_search(e, a, say):
    first = {q: round(e.search(q)[0], 1) for q in QUERIES}
    say(first=first)
    for threads in (1, 4):
        for q, r in timings(e, a.n, threads).items():
            say(threads=threads, q=q, **r)
    say(mem=e.mem())


def do_first(e, a, say):
    got = [e.search(q) for q in ('needle7', 'session store', 'zzqxv', 'needle7')]
    say(first_ms=round(got[0][0]), then_ms=[round(g[0]) for g in got[1:]], status=got[0][1], hits=len(got[0][2].get('results', [])), incomplete=got[0][2].get('incomplete'))


def do_long(e, a, say):
    c = db(a.home)
    chat, sid, n = c.execute("SELECT c.rowid, c.session_id, COUNT(*) FROM chats c JOIN items i ON i.chat=c.rowid WHERE c.agent_id='' GROUP BY 1 ORDER BY 3 DESC LIMIT 1").fetchone()
    last = lambda: c.execute('SELECT MAX(id) FROM items WHERE chat=?', (chat,)).fetchone()[0]
    def get(path, n=15):
        ms = []
        for _ in range(n):
            t = time.time()
            status = e.raw(path)[0]
            ms.append((time.time() - t) * 1000)
        return dict(spread(ms), first=round(ms[0], 1), status=status)
    say(items=n, newest=get('/sessions/%s/conversation?limit=200' % sid), old_page=get('/sessions/%s/conversation?limit=200&before=3000' % sid), find=get('/sessions/%s/find?q=needle' % sid, 5), search=get('/search?q=session'), mem=e.mem())
    t = time.time()
    status, reply = spawn(e, 'copilot', sid, 'goes on', True)
    say(resumed_ms=round((time.time() - t) * 1000), status=status, reply=reply if status >= 300 else None)
    idle = lambda: e.get('/sessions/' + sid)[1].get('mode') == 'input'
    for turn in range(6):
        t = time.time()
        while not idle() and time.time() - t < 20:
            time.sleep(.02)
        time.sleep(13)
        cpu, io, at = e.cpu(), e.written(), last()
        t = time.time()
        status = e.get('/sessions/%s/message' % sid, {'text': 'longturn%d please' % turn})[0]
        sent, seen = (time.time() - t) * 1000, None
        while time.time() - t < 20:
            if last() > at:
                seen = (time.time() - t) * 1000
                break
            time.sleep(.005)
        hits = e.search('longturn%d' % turn)
        time.sleep(.5)
        while not idle() and time.time() - t < 20:
            time.sleep(.02)
        time.sleep(13)
        say(turn=turn, status=status, send_ms=round(sent, 1), on_disk_ms=round(seen or -1), search_ms=round(hits[0]), hits=len(hits[2].get('results', [])), items=last() - at, cpu_ms=round((e.cpu() - cpu) * 1000), written_kb=round((e.written() - io) / 1000), mem=e.mem()['Anonymous'])


def spawn(e, provider, sid, text, resume=False):
    script = e.home + '/agent'
    if not os.path.exists(script):
        source = os.path.join(HERE, '../../services/claudemon/tests/support/agents.py')
        shutil.copy(os.environ.get('AGENTS_PY', source), script)
        os.chmod(script, 0o755)
    body = dict(provider=provider, bin=script, cwd=e.home, session_id=sid, first_message=text)
    if provider == 'codex':
        body['transport'] = 'stream'
    if resume:
        body['resume'] = sid
    return e.get('/sessions/spawn-managed', body)


LIVE = ['claude', 'codex', 'opencode', 'pi', 'copilot']


def do_load(e, a, say):
    agents = [(LIVE[n % len(LIVE)], str(uuid.uuid4())) for n in range(a.agents)]
    for n, (provider, sid) in enumerate(agents):
        status, reply = spawn(e, provider, sid, 'live%d starts' % n)
        if status >= 300:
            say(provider=provider, status=status, reply=reply)
    time.sleep(3)
    turns, ends, lat = [0] * len(agents), time.time() + a.seconds, {'search': [], 'open': [], 'history': [], 'fresh': []}
    cpu, io, t0 = e.cpu(), e.written(), time.time()
    count = lambda: db(a.home).execute('SELECT COUNT(*) FROM items WHERE chat IN (SELECT rowid FROM chats WHERE session_id IN (%s))' % ','.join('?' * len(agents)), [s for _, s in agents]).fetchone()[0]
    items = count()

    def talk(n):
        sid = agents[n][1]
        while time.time() < ends:
            if e.get('/sessions/' + sid)[1].get('mode') == 'input':
                turns[n] += 1
                mark = 'live%dturn%d' % (n, turns[n])
                e.get('/sessions/%s/message' % sid, {'text': mark + ' please look at the store again'})
                if not a.no_search and turns[n] % 3 == 0:
                    t = time.time()
                    while time.time() - t < 20:
                        reply = e.search(mark)[2]
                        if isinstance(reply, dict) and reply.get('results'):
                            break
                        time.sleep(.02)
                    lat['fresh'].append((time.time() - t) * 1000)
            time.sleep(.05)

    def look():
        n = 0
        while time.time() < ends:
            n += 1
            if not a.no_search:
                lat['search'].append(e.search(QUERIES[n % len(QUERIES)])[0])
            for name, path in (('open', '/sessions/%s/conversation?limit=200' % agents[n % len(agents)][1]), ('history', '/history?limit=50')):
                t = time.time()
                e.raw(path)
                lat[name].append((time.time() - t) * 1000)
            time.sleep(.1)

    peak = [0]

    def watch():
        while time.time() < ends:
            peak[0] = max(peak[0], e.mem()['Anonymous'])
            time.sleep(.2)
    threads = [threading.Thread(target=talk, args=(n,)) for n in range(len(agents))] + [threading.Thread(target=look), threading.Thread(target=watch)]
    [t.start() for t in threads]
    [t.join() for t in threads]
    time.sleep(13)  # until quiet chats are indexed
    wrote = count() - items
    say(turns=sum(turns), by_agent=dict(zip([p for p, _ in agents], turns)), items=wrote, cpu_s=round(e.cpu() - cpu, 2), written_mb=round((e.written() - io) / 1e6, 1),
        cpu_ms_per_item=round((e.cpu() - cpu) * 1000 / max(1, wrote), 2), kb_per_item=round((e.written() - io) / 1e3 / max(1, wrote), 1), peak_anon_mb=peak[0],
        state=index_state(a.home), **{k: spread(v) for k, v in lat.items()})
    for _, sid in agents:
        e.get('/sessions/%s/signal' % sid, {'signal': 'SIGTERM'})
    time.sleep(2)


if __name__ == '__main__':
    main()
