#!/usr/bin/env python3
"""Answers in thousands of small pieces, as fast as they can be sent, from one or
many agents at once: how long requests wait, whether each answer is whole and in
order (live, saved, after a restart), whether an interrupt and a message get
through, and what it costs.
   fast.py <provider> [pty] n=1 words=25000 [cut] [queue] [die] [kill]
A word is 8 bytes. COV_STANDIN=1: stand-ins (claude and codex too). cut: an
interrupt in the middle of the first one's answer. queue: a message into it.
die: the agents are killed as soon as the answer has ended.
exits: a stand-in ends itself right behind its last line. kill: kill -9 of the
engine in the middle."""
import sys; sys.path.insert(0, '/home/user/rev/cov/scripts/chat-coverage')
from rig import *
import re, threading, glob
signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
provider, flags = sys.argv[1], sys.argv[2:]
opt = lambda k, d: int(next((f.split('=')[1] for f in flags if f.startswith(k + '=')), d))
N, W = opt('n', 1), opt('words', 25000); PTY = 'pty' in flags; bad = []
FIXED = STANDIN and provider in ('copilot', 'opencode', 'pi', 'claude', 'codex'); KEPT = '/home/user/rev/roots/others-oc-plugin'


def check(ok, what, seen=''):
    print('%-4s %s%s' % ('ok' if ok else 'FAIL', what, '' if ok else ' | ' + str(seen)[:900]), flush=True); bad.extend([] if ok else [what]); return ok


def tried(run):
    try: return run()
    except Exception as e: return 'REFUSED %r' % e


class R(Rig):
    def settle_in(self, config):
        super().settle_in(config)
        if os.path.isdir(KEPT): shutil.copytree(KEPT, self.home + '/.config/opencode', dirs_exist_ok=True)
        open(self.home + '/words', 'w').write('5')
        if STANDIN:
            s = open(TREE + '/services/claudemon/tests/support/agents.py').read(); a = s
            s = s.replace('WORDS + 1', "int(open(HOME + '/words').read()) + 1").replace('time.sleep(0.01)', 'pass')
            s = s.replace("struct.pack('!H', len(body))\n", "struct.pack('!H', len(body)) if len(body) < 65536 else bytes([mask | 127]) + struct.pack('!Q', len(body))\n")
            assert s != a
            if 'exits' in flags:
                for x in ("            line({'type': 'agent_end', 'messages': []})\n", "        self.tell('turn/completed', {'threadId': self.thread, 'turn': self.last})\n"): assert x in s; s = s.replace(x, x + x[:len(x) - len(x.lstrip())] + 'bye()\n')
                x = "'usage': {'input_tokens': 9, 'output_tokens': 9}})\n\n    def ask"; assert x in s; s = s.replace(x, x.replace('\n\n', '\n        bye()\n\n')); s = s.replace("def line(value):", "def bye():\n    if int(open(HOME + '/words').read()) > 5:\n        sys.stdout.flush()\n        os._exit(0)\n\n\ndef line(value):")
            for c in ('copilot', 'opencode', 'pi', 'claude', 'codex'): p = self.root + '/bin/' + c; open(p, 'w').write(s); os.chmod(p, 0o755)
            c = json.load(open(self.config + '/config.yaml')); c['agents'] = {'binaries': {k: self.root + '/bin/' + k for k in ('claude', 'codex')}}; open(self.config + '/config.yaml', 'w').write(json.dumps(c) + '\n')
        p = self.root + '/bin/agy'; s = open(p).read(); b = "say = '\\n'.join(re.findall(r'^\\s*SAY (.*)$', asked, re.M))"; assert b in s
        if 'exits' in flags: x = "out({'id': i, 'result': {'stopReason': 'end_turn'}})"; assert x in s; s = s.replace(x, x + "; len(say) > 4000 and os._exit(0)")
        open(p, 'w').write(s.replace("        for w in re.findall(r'\\s*\\S+\\s*', say)", "        say = re.sub(r'FAST (\\w+) (\\d+)', lambda m: ' '.join('%s-a%d' % (m[1], i + 1) for i in range(int(m[2]))), say)\n        for w in re.findall(r'\\s*\\S+\\s*', say)"))
    def model_up(self):
        m = open(HERE + '/fake_model.py').read(); a = "    say = '\\n'.join(v for k, v in lines if k == 'SAY')\n"; b = "    def words(self, what):\n"; assert a in m and b in m
        m = m.replace(a, a + "    say = re.sub(r'FAST (\\w+) (\\d+)', lambda m: ' '.join('%s-a%d' % (m[1], i + 1) for i in range(int(m[2]))), say)\n").replace(b, b + "        if len(what['text']) > 4000:\n            yield from re.findall(r'\\S+\\s*', what['text']); return\n")
        m = m.replace("daemon_threads = True", "daemon_threads = True; request_queue_size = 100")
        open(self.root + '/fast_model.py', 'w').write(m); self.fake = subprocess.Popen(['python3', self.root + '/fast_model.py', str(self.model), self.log])
    def agents(self):
        want = ('HOME=' + self.home).encode(); out = []
        for pid in filter(str.isdigit, os.listdir('/proc')):
            try:
                if int(pid) not in (self.serve.pid, self.fake.pid) and want in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0'): out.append(int(pid))
            except OSError: pass
        return out


def in_order(text, whole=True):
    """'' if the words of each answer are 1, 2, 3 ... with none missing."""
    last, tag, done, runs = 0, None, 0, []
    for w in text.split():
        m = re.fullmatch(r'(t\d+-[ab]|\w+-a)(\d+)', w)
        if not m: runs.append(w[:30]); continue
        n = int(m[2])
        if m[1] != tag or n == 1: runs.append([m[1], n, n]); tag = m[1]
        elif n != last + 1: runs.append([m[1], n, n])
        else: runs[-1][2] = n
        last = n
    return runs


def cpu(pid): f = open('/proc/%d/stat' % pid).read().rsplit(')', 1)[1].split(); return (int(f[11]) + int(f[12])) / 100
def mem(pid, k='VmHWM'): return int(next(l for l in open('/proc/%d/status' % pid) if l.startswith(k)).split()[1]) >> 10


FOLLOW = r'''
import sys, json, time, signal, urllib.request
from websockets.sync.client import connect
port, api, token, id, out = sys.argv[1:6]; seen = dict(ready=0, read=0, delta=0, seq=-1, gap=0, slow=0); parts = []; active = False; epoch = None; seq = 0; mark = [None]; stop = []
signal.signal(signal.SIGTERM, lambda *_: stop.append(1))
def put(items):
    for x in items:
        if x['kind'] != 'assistant_text': mark[0] = None; continue
        if mark[0] != x.get('message_id', ''): parts.append('\\n')
        mark[0] = x.get('message_id', ''); parts.append(x['text'])
def read():
    global seq, epoch
    t = time.time(); r = json.load(urllib.request.build_opener(urllib.request.ProxyHandler({})).open('http://127.0.0.1:%s/sessions/%s/conversation' % (api, id), timeout=100)); seen['read'] += 1; seen['slow'] = max(seen['slow'], time.time() - t)
    del parts[:]; mark[0] = None; put(r['items']); seq, epoch = r['seq'], r.get('epoch')
ws = connect('ws://127.0.0.1:%s/bus' % port, additional_headers={'Authorization': 'Bearer ' + token}, max_size=None, proxy=None, ping_interval=None, open_timeout=120); ws.recv(timeout=120)
ws.send(json.dumps({'op': 'subscribe', 'topics': ['sessions.conversation.' + id]}))
while not stop:
    try: f = json.loads(ws.recv(timeout=0.5))
    except TimeoutError: continue
    d = f.get('data') or f.get('payload') or (f.get('event') or {}).get('data') if isinstance(f, dict) else None
    if not isinstance(d, dict) or d.get('session_id') != id: continue
    if d.get('ready'):
        seen['ready'] += 1
        if (d.get('epoch'), d.get('seq')) != (epoch, seq): read()
        continue
    n = len(d.get('items') or []); seen['delta'] += 1
    if d.get('epoch') == epoch and d['seq'] <= seq: continue
    if d.get('reset'): del parts[:]; epoch = d.get('epoch')
    elif d['seq'] - n != seq or d.get('epoch') != epoch: seen['gap'] += 1; read(); continue
    seq = d['seq']; put(d.get('items') or [])
json.dump(dict(seen, text=''.join(parts)), open(out, 'w'))
'''
rig = R('fast'); more = {'transport': 'pty'} if PTY else {'instructions': 'Be brief.'} if 'rpc' in sys.argv else {}; curl = follower = None; waits = {'sessions': [], 'health': [], 'chat': []}; stop = threading.Event()
def wait_for(name, path):
    while not stop.is_set():
        t = time.time(); r = tried(lambda: rig.http('GET', path, timeout=200)[0]); d = time.time() - t
        if r == 200: waits[name].append(d)
        time.sleep(0.15)
def texts(id): return '\n'.join(i['text'] for i in rig.items(id) if i['kind'] == 'assistant_text')
def want_runs(k): return [1, W]


try:
    rig.model_up(); rig.start(); ids = []
    def begin(k):
        for t in range(3):
            r = tried(lambda: rig.launch(provider, 'SAY hello-%d' % k, engine=(provider in ('pi', 'opencode')), **more) if provider in ('pi', 'opencode') else one_bus('launch.spawn', dict(provider=provider, cwd=rig.project, skipPermissions=True, message='SAY hello-%d' % k, **({'acpAgent': 'oc'} if provider == 'acp' else {}), **more))['sessionId'])
            if not str(r).startswith('REFUSED'): ids.append(r); return
        print('not started', r)
    def one_bus(method, params):
        ws = connect('ws://127.0.0.1:%d/bus' % rig.port, additional_headers={'Authorization': 'Bearer ' + rig.token}, max_size=None, open_timeout=200, proxy=None, ping_interval=None); ws.recv(timeout=200)
        ws.send(json.dumps({'op': 'call', 'id': 'x', 'method': method, 'params': params}))
        try:
            while True:
                f = json.loads(ws.recv(timeout=200))
                if f.get('id') == 'x':
                    if f['op'] == 'error': raise Refused(str(f.get('error')))
                    return f.get('result')
        finally: ws.close()
    for k in range(0, N, 4):
        ts = [threading.Thread(target=begin, args=(j,)) for j in range(k, min(N, k + 4))]; [t.start() for t in ts]; [t.join() for t in ts]
    for k, id in enumerate(ids): check(rig.has(id, 't' if FIXED else 'hello', 120), 'agent %d is up' % k, rig.chat(id)) if k == 0 or not rig.has(id, 't' if FIXED else 'hello', 120) else 0; rig.settled(id)
    for i in [i for i in ids if rig.row(i).get('mode') == 'stopped']: print('   stopped before it began:', rig.chat(i)[-2:], rig.row(i).get('last_turn')); ids.remove(i)
    time.sleep(1); open(rig.home + '/words', 'w').write(str(W)); base = {i: len(rig.items(i)) for i in ids}
    live = open(rig.root + '/live.sse', 'wb'); curl = subprocess.Popen(['curl', '-sN', '--noproxy', '*', 'http://127.0.0.1:%d/conversation/stream' % rig.api], stdout=live); open(rig.root + '/follow.py', 'w').write(FOLLOW.replace('\\\\n', '\\n')); follower = subprocess.Popen(['python3', rig.root + '/follow.py', str(rig.port), str(rig.api), rig.token, ids[-1], rig.root + '/follow.json']); time.sleep(0.5)
    th = [threading.Thread(target=wait_for, args=a, daemon=True) for a in (('sessions', '/sessions'), ('health', '/health'), ('chat', '/sessions/%s/conversation?limit=20' % ids[-1]))]; [t.start() for t in th]
    c0, t0 = cpu(rig.serve.pid), time.time(); tell = []
    def go(k): t = time.time(); tell.append((tried(lambda: one_bus('sessions.sendMessage', {'sessionId': ids[k], 'text': 'SAY FAST k%d %d' % (k, W)})), time.time() - t))
    ts = [threading.Thread(target=go, args=(k,)) for k in range(len(ids))]; [t.start() for t in ts]; [t.join() for t in ts]
    refused = [x for x in tell if str(x[0]).startswith('REFUSED')]; check(not refused, 'messages taken', refused[:2]); print('   send took at most %.2f s' % max(x[1] for x in tell)); notes = []
    def middle():
        end = time.time() + 100
        while time.time() < end and not re.search(r'-a(5\d\d|\d{4,})\b', str(tried(lambda: rig.http('GET', '/sessions/%s/conversation?limit=4' % ids[0], timeout=200)))[-400:]): time.sleep(0.05)
    if 'queue' in flags: middle(); t = time.time(); r = tried(lambda: one_bus('sessions.sendMessage', {'sessionId': ids[0], 'text': 'SAY queued-kiwi'})); print('   message into the answer: %.2f s %s' % (time.time() - t, str(r)[:120]))
    if 'cut' in flags: middle(); t = time.time(); r = tried(lambda: one_bus('sessions.signal', {'sessionId': ids[0], 'signal': 'SIGINT'})); d = time.time() - t; rig.settled(ids[0], 100); print('   interrupt: answered in %.2f s, at its prompt after %.2f s %s' % (d, time.time() - t, str(r)[:80]))
    if 'kill' in flags: middle(); rig.kill(); time.sleep(1); rig.start(); c0 = 0
    end = time.time() + opt("wait", 500); last = {i: 0 for i in ids}; died = set()
    marker = lambda k: ('-b%d' % W if FIXED else 'k%d-a%d' % (k, W))
    done = set()
    while time.time() < end and len(done) < len(ids):
        for k, id in enumerate(ids):
            if id in done: continue
            if 'cut' in flags and k == 0: done.add(id); continue
            r = str(tried(lambda: rig.http('GET', '/sessions/%s/conversation?limit=3' % id, timeout=200)))
            if marker(k) in r: done.add(id)
        time.sleep(0.05 if 'die' in flags else 0.3)
    if 'die' in flags: [os.kill(p, 9) for p in rig.agents()]
    took = time.time() - t0; used = cpu(rig.serve.pid) - c0; stop.set(); [t.join(30) for t in th]
    check(len(done) == len(ids), 'all answers ended', '%d of %d' % (len(done), len(ids)))
    for id in ids: rig.settled(id, 60)
    time.sleep(1.5); modes = [rig.row(i).get('mode') for i in ids]; check(set(modes) <= ({'stopped'} if {'die', 'exits'} & set(flags) and provider != 'copilot' else {'input', 'idle'}), 'rows at rest', modes)
    print('   %.1f s, engine cpu %.1f s (%.0f%%), rss %d MB, peak %d MB' % (took, used, used / took * 100, mem(rig.serve.pid, 'VmRSS'), mem(rig.serve.pid)))
    for n, w in waits.items(): w.sort(); print('   %-9s %4d asked, half in %.3f s, 95%% in %.3f, longest %.2f s' % (n, len(w), w[len(w) // 2], w[int(len(w) * .95)], w[-1]) if w else '   %s none' % n)
    def look(what):
        wrong = []
        for k, id in enumerate(ids):
            runs = [r for r in in_order(texts(id)) if isinstance(r, list) and not (FIXED and r[2] == 5)]; full = [r[1:] for r in runs]
            ok = full == [[1, W]] * (2 if FIXED else 1) * (1 if not (FIXED and 'queue' in flags and k == 0) else 2)
            if 'cut' in flags and k == 0: ok = len(full) >= 1 and full[0][0] == 1 and len(full) <= 2
            if not ok: wrong.append((k, runs[:6], len(runs)))
        check(not wrong, '%s: every answer whole and in order' % what, '%d of %d wrong: %s' % (len(wrong), len(ids), wrong[:4]))
    look('read')
    if 'kill' not in flags:
        follower.terminate(); follower.wait(60)
        if not os.path.exists(rig.root + '/follow.json'): print('   an open chat on the bus: could not connect or read in time')
        else:
            f = json.load(open(rig.root + '/follow.json')); got = [r for r in in_order(f.pop('text')) if isinstance(r, list) and not (FIXED and r[2] == 5)]; now = [r for r in in_order(texts(ids[-1])) if isinstance(r, list) and not (FIXED and r[2] == 5)]; print('   an open chat on the bus:', f); check(got == now, 'an open chat shows what is read', (got[:5], now[:5]))
    curl.terminate(); curl.wait(); live.close()
    heard = {}; gaps = {}; at = {}; mark = {}
    for l in open(rig.root + '/live.sse', errors='replace'):
        if not l.startswith('data:') or '"session_id"' not in l: continue
        d = json.loads(l[5:]); i = d['session_id']; n = len(d['items'])
        if d.get('reset'): heard[i] = []
        elif i in at and d['seq'] - n != at[i]: gaps[i] = gaps.get(i, 0) + 1
        at[i] = d['seq']; h = heard.setdefault(i, [])
        for x in d['items']:
            if x['kind'] != 'assistant_text': mark[i] = None; continue
            if mark.get(i) != x.get('message_id', ''): h.append('\n')
            mark[i] = x.get('message_id', ''); h.append(x['text'])
    if 'kill' not in flags:
        wrong = [(k, r[:5]) for k, i in enumerate(ids) for r in [[r for r in in_order(''.join(t for t in heard.get(i, []))) if isinstance(r, list)]] if i not in gaps and any(a != 1 for _, a, _ in r)]
        print('   live: %d kB, sessions with gaps %d (%d gaps)' % (os.path.getsize(rig.root + '/live.sse') >> 10, len(gaps), sum(gaps.values()))); check(not wrong, 'live: in order where the stream had no gap', wrong[:3])
    if 'queue' in flags and not FIXED: check(rig.has(ids[0], 'queued-kiwi', 30), 'the message into the answer is answered', rig.chat(ids[0])[-2:])
    if 'cut' in flags: rig.say(ids[0], 'SAY after-cut'); check(rig.has(ids[0], 'after-cut', 40), 'after the interrupt the next message is answered', rig.chat(ids[0])[-3:]); rig.settled(ids[0])
    if 'die' not in flags: [tried(lambda: rig.end(i)) for i in ids]
    time.sleep(1); look('stopped'); rig.restart(); look('engine new')
    if provider in ('claude', 'codex'): rig.stop(); [os.remove(p) for p in glob.glob(rig.root + '/data/chats.db*')]; rig.start(); time.sleep(0.5); was = len(bad); look('as an import (its file)')
finally:
    for p in (curl, follower):
        if p and p.poll() is None: p.kill()
    rig.close(); log = open(rig.root + '/serve.log').read(); check('panicked' not in log, 'no panic', log[-400:]); print('   lagged %d' % log.count('lagged'))
    if sys.exc_info()[0]: bad.append('ended by %r' % (sys.exc_info()[1],))
    print('== %s %s: %s' % (os.path.basename(BIN), ' '.join(sys.argv[1:]), 'all held' if not bad else '%d FAILED %s' % (len(bad), bad)))
