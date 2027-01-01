#!/usr/bin/env python3
"""Random walks of a real Codex and an engine that goes and comes: after each turn, at rest, after a stop, a start
and a resume the chat is compared, item by item (kind, id, words, results), with an import of the same rollout by
a second engine with an empty chats.db (and the rollout as this script reads it), and with what a reader of
/conversation/stream has put together.
   walk.py <stream|pty> <unique|turn|same> <seed> [turns=4] [opts: noid perm fo plain calm bg upd]   one walk, from the seed
   walk.py plan <plan.json>                                                                   one walk, as written there
bg: many commands that go on after their call, polls and interrupts; upd: a clean restart is an update's (agents go on)
plain: few equal texts; calm: no failures and interrupts. The plan is printed, and saved in the root as plan.json."""
import sqlite3, sys, threading
sys.path.insert(0, '/home/user/rev/cody')
from cody_lib import *
import cody_lib
HERE_ = os.path.dirname(os.path.abspath(__file__))

# -- a walk, as data ------------------------------------------------------------
def make(t, ids, seed, turns=4, opts=()):
    R = random.Random('%s-%s-%s-%s' % (t, ids, seed, ' '.join(opts))); n = [0]
    equal, calm = 'plain' not in opts, 'calm' in opts
    SAYS = ['ok', 'ok', 'done', 'I look at it now', 'same words in every answer of this one']
    def num():
        n[0] += 1
        return R.choice([1, 1, 2]) if equal and R.random() < .7 else n[0] + 10
    def words():
        if equal and R.random() < .7: return R.choice(SAYS)
        n[0] += 1; return ' '.join('w%d-%d' % (n[0], i) for i in range(R.choice([2, 6, 20])))
    def ends(): return R.choice([.5, 1, 1.5, 2, 2.5, 3, 4, 6, 9, 14])
    def script():
        out = []
        if 'bg' in opts:
            for _ in range(R.randint(1, 4) if ids != 'same' else 0):
                n[0] += 1; out.append(R.choice(['CALL exec_command {"cmd": "sleep %s; echo m-%d", "yield_time_ms": 250}' % (ends(), n[0] + 10)] * 4 + ['CALL exec_command {"cmd": "read x; echo m-%d-$x", "yield_time_ms": 250, "tty": true}\nPOLL {"chars": "hi\\n", "yield_time_ms": 300}' % (n[0] + 10)]))
                if R.random() < .3: out.append('POLL {"chars": "", "yield_time_ms": %d}' % R.choice([300, 1500]))
        for _ in range(R.randint(0, 6)):
            k = R.choice(['tool'] * 4 + ['slowtool', 'pair', 'say', 'say', 'think', 'bg'] + ([] if calm else ['cut1', 'fail1']) + (['esc', 'esc'] if 'perm' in opts else []) + (['fo', 'fo'] if 'fo' in opts else []))
            if k in ('pair', 'bg') and ids == 'same': k = 'tool'     # two of one id at work at once: wrong in every version
            if R.random() < .6: out.append('WAIT %.1f' % R.uniform(.1, .7))
            if k == 'tool': out.append('TOOL echo m-%d' % num())
            if k == 'slowtool': out.append('TOOL sleep %.1f; echo m-%d' % (R.choice([.3, .8]), num()))
            if k == 'pair': p = num(); out += ['TOOL echo m-%d-p' % p, '+TOOL echo m-%d-%s' % (p, R.choice('pq'))]
            if k == 'say':
                if R.random() < .4: out.append('SLOW %.1f' % R.choice([.5, 1]))
                out.append('SAY ' + words())
            if k == 'think': out.append('THINK ' + R.choice(['a thought', 'thought %d' % num()]))
            if k == 'bg': out.append('CALL exec_command {"cmd": "sleep %s; echo m-%d", "yield_time_ms": 250}' % (R.choice([1, 2, 4]), num()))
            if k == 'cut1': out.append('CUT1 ' + R.choice(['one two three four five six', 'same words in every answer of this one']))
            if k == 'fail1' and R.random() < .3: out.append('FAIL1 x')
            if k == 'esc': out.append('CALL exec_command {"cmd": "echo m-%d", "sandbox_permissions": "require_escalated", "justification": "j"}' % num())
            if k == 'fo': out.append('CALL view_image {"path": "/m-fo-%d.png"}' % num())
        end = R.choice(['say'] * 8 + ['none'] + ([] if calm else ['fail', 'cut']))
        if end == 'say':
            s = R.choice([0, 0, 1, 2.5] if 'bg' not in opts else [0, 1, 2.5, 4])
            if s: out.append('SLOW %s' % s)
            out.append('SAY ' + words())
        if end == 'fail': out.append('FAIL x')
        if end == 'cut': out.append('CUT one two three four five six')
        if not any(l.split()[0].lstrip('+') in ('SAY', 'TOOL', 'CALL', 'POLL', 'FAIL', 'CUT') for l in out): out.append('SAY ok')
        return ' ;; '.join(out) if R.random() < .5 else '\n'.join(out)
    plan = dict(transport=t, ids=ids, seed=seed, opts=list(opts), turns=[])
    for q in range(turns):
        text = script()
        took = sum(float(x) for x in re.findall(r'(?:WAIT|SLOW|sleep) ([\d.]+)', text)) + .5
        ev = []
        for _ in range(R.choice([0, 1, 1, 2, 2, 3, 4, 5])):
            when = R.choice([round(R.uniform(.3, took), 1)] * 4 + ['start', 'end', 'call', 'soon'])
            ev.append([when, R.choice(['kill', 'kill', 'kill', 'kill', 'term']), round(R.choice([0, 0, .2, .5, 1, took]), 1)])
        for _ in range(R.choice([0, 0, 0, 1, 1, 2, 3])): ev.append([round(R.uniform(.3, took), 1), 'say', R.choice(['ok', 'ok', 'go on', script() if R.random() < .5 else 'ok'])])
        if not calm:
            for _ in range(R.choice([0, 0, 0, 0, 1] if 'bg' not in opts else [0, 0, 1, 1])): ev.append([round(R.uniform(.3, took), 1), R.choice(['int', 'int', 'xint', 'awayint'] if t == 'pty' else ['int']), None])
            if t == 'pty' and R.random() < .15: ev.append([round(R.uniform(.3, took), 1), 'esc', None])
            if R.random() < .12: ev.append([round(R.uniform(.3, took), 1), R.choice(['agentkill', 'bothkill']), None])
        if t == 'pty':
            for _ in range(R.choice([0, 0, 1])): ev.append([round(R.uniform(.3, took), 1), 'type', R.choice(['ok', 'ok', 'go on'])])
        ev.sort(key=lambda e: e[0] if not isinstance(e[0], str) else {'start': .2, 'call': .4, 'soon': R.uniform(.3, took), 'end': took + 1}[e[0]])
        # Some of what is sent comes just as an engine is up; some restarts just behind another.
        for i, e in enumerate(ev):
            if i and ev[i - 1][1] in ('kill', 'term') and R.random() < .5: e[0] = 'soon'
        plan['turns'].append(dict(send=text, events=ev, rest=R.choice([[], [], ['kill'], ['term'], ['kill', 'term']]), pause=R.choice([0, .3, 1])))
    return plan


# -- the rollout, and the two engines --------------------------------------------
class WalkRig(CodyRig):
    def __init__(self, name, ids, more=()):
        self.update = 'upd' in more; self.more = [o for o in more if o == 'noid']; super().__init__(name, ids)
        f = self.home + '/.codex/config.toml'; s = open(f).read()
        open(f, 'w').write(s.replace('requires_openai_auth = false\n', 'requires_openai_auth = false\nstream_max_retries = 1\nrequest_max_retries = 1\n'))

    def start(self, *a, **k):
        if not self.fake or self.fake.poll() is not None:
            self.fake = subprocess.Popen(['python3', HERE_ + '/model.py', str(self.model), self.log, self.ids] + self.more); time.sleep(.3)
        return super().start(*a, **k)

    def env(self): return dict(super().env(), **({'WORKSPACER_AGENT_SHIM': 'detach'} if self.update else {}))

    def agents(self):
        """Its Codex processes and their shims."""
        out = []
        for pid in filter(str.isdigit, os.listdir('/proc')):
            try:
                c = open('/proc/%s/cmdline' % pid, 'rb').read(); e = open('/proc/%s/environ' % pid, 'rb').read()
            except OSError: continue
            if ('HOME=' + self.home).encode() in e.split(b'\0') and b'model.py' not in c and int(pid) != self.serve.pid: out.append((int(pid), c.replace(b'\0', b' ').decode()))
        return out


class Judge(Rig):
    """Imports the rollout as it is now into an empty chats.db."""
    def __init__(self, rig):
        self.of = rig; super().__init__('judge-' + os.path.basename(rig.root)); self.fake = rig.fake

    def says(self, id):
        data = self.root + '/data'
        shutil.rmtree(data, ignore_errors=True); os.makedirs(data)
        a, b = sqlite3.connect('file:%s/data/state.db?mode=ro' % self.of.root, uri=True), sqlite3.connect(data + '/state.db'); a.backup(b); a.close(); b.close()
        for d in ('/.codex/sessions', '/.workspacer/codex-threads'):
            shutil.rmtree(self.home + d, ignore_errors=True); shutil.copytree(self.of.home + d, self.home + d)
        for n in range(5):
            self.port, self.api, self.hook, self.mcp = free(), free(), free(), free()
            try: self.start(); break
            except RuntimeError:
                if n == 4: raise
        end = time.time() + 30
        try:
            while True:
                s, got = self.http('GET', '/sessions/%s/conversation' % id)
                if s == 200: return got['items']
                if time.time() > end: raise RuntimeError('judge: %s %s' % (s, str(got)[:300]))
                time.sleep(.3)
        finally: self.kill()


class Reader(threading.Thread):
    """What a window does: a stream of deltas, a whole read where there is a gap."""
    def __init__(self, rig, id):
        super().__init__(daemon=True); self.rig, self.id = rig, id; self.items, self.seq, self.epoch = [], 0, None
        self.twice = {}; self.over = False; self.lock = threading.Lock(); self.resets = self.whole = 0; self.log = []; self.before = ([], {}); self.gone = {}; self.seen = []

    def get(self):
        s, r = self.rig.http('GET', '/sessions/%s/conversation' % self.id, timeout=10)
        if s == 200:
            with self.lock: self.items, self.seq, self.epoch = r['items'], r.get('seq') or 0, r.get('epoch')
            self.whole += 1; self.look()
        self.log.append('%.1f get %s seq %s epoch %s' % (time.time() % 1000, s, self.seq, self.epoch))

    def look(self):
        """What stands twice: since when."""
        now, seen, double = time.time(), set(), set()
        for i in joined(self.items):
            k = (i['kind'], i.get('message_id') or i.get('item_id') or i.get('id') or i.get('tool_use_id') or i.get('uuid'))
            if k[0] in ('tool_use', 'tool_result') and self.rig.ids != 'unique' or not k[1]: continue
            if k in seen: double.add(k)
            seen.add(k)
        for k in double: self.twice.setdefault(k, [now, now])[1] = now
        # What a person sees jump, vanish or shrink.
        keys, text = [], {}
        for i in self.items:
            k = (i['kind'], i.get('message_id') or i.get('item_id') or i.get('id') or i.get('tool_use_id') or i.get('uuid'))
            if k[0] == 'decision' or not k[1] or k[0] in ('tool_use', 'tool_result') and self.rig.ids != 'unique': continue
            if k not in text: keys.append(k)
            text[k] = text.get(k, '') + str(i.get('text') or i.get('content') or '')
        old, old_text = self.before; self.before = keys, text
        for k in old:
            if k not in text: self.gone.setdefault(k, now); self.seen.append('%.1f gone %s %r' % (now % 1000, k, old_text[k][:30]))
            elif len(text[k]) < len(old_text[k]): self.seen.append('%.1f shorter %s %d to %d' % (now % 1000, k, len(old_text[k]), len(text[k])))
        for k in keys:
            if k in self.gone: self.seen.append('%.1f back %s after %.1f s' % (now % 1000, k, now - self.gone.pop(k)))
        a, b = [k for k in old if k in text], [k for k in keys if k in old_text]
        if a != b:
            import difflib
            self.seen.append('%.1f moved %s' % (now % 1000, [x for x in difflib.ndiff([str(k) for k in a], [str(k) for k in b]) if x[0] in '+-'][:6]))

    def run(self):
        while not self.over:
            try:
                req = urllib.request.Request('http://127.0.0.1:%d/conversation/stream' % self.rig.api)
                with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=20) as r:
                    self.get()
                    for line in r:
                        if self.over: return
                        if not line.startswith(b'data:'): continue
                        d = json.loads(line[5:])
                        if d.get('session_id') != self.id or d.get('reactions') is not None: continue
                        self.log.append('%.1f delta seq %s epoch %s reset %s +%d' % (time.time() % 1000, d['seq'], d['epoch'], d['reset'], len(d['items'])))
                        if d['reset']:
                            with self.lock: self.items, self.seq, self.epoch = list(d['items']), d['seq'], d['epoch']
                            self.resets += 1
                        elif d['epoch'] != self.epoch or d['seq'] > self.seq + len(d['items']): self.get()
                        elif d['seq'] > self.seq:
                            with self.lock: self.items = self.items + d['items'][-(d['seq'] - self.seq):]; self.seq = d['seq']
                        self.look()
            except Exception as e: self.log.append('%.1f %r' % (time.time() % 1000, e)); time.sleep(.1)


def joined(items):
    """Pieces of one message side by side are one."""
    out = []
    for i in items:
        l = out[-1] if out else {}
        if i['kind'] in ('assistant_text', 'reasoning') and l.get('kind') == i['kind'] and l.get('message_id') == i.get('message_id') and l.get('item_id') == i.get('item_id'): out[-1] = dict(l, text=l['text'] + i['text'])
        else: out.append(i)
    return out


def flat(items):
    """(kind, id, words)"""
    out = []
    for i in joined(items):
        k = i['kind']
        if k == 'user_message': out.append((k, i.get('uuid'), i['text'].strip()))
        elif k == 'assistant_text': out.append((k, i.get('message_id'), i['text'].strip()))
        elif k == 'reasoning': out.append((k, i.get('item_id'), i['text'].strip()))
        elif k == 'tool_use': out.append((k, i['id'], i['name'] + ' ' + json.dumps(i['input'], sort_keys=True)))
        elif k == 'tool_result': out.append((k, i['tool_use_id'], str(i.get('is_error')) + ' ' + (i['content'] if isinstance(i['content'], str) else json.dumps(i['content']))))
        else: out.append((k, None, json.dumps({a: b for a, b in i.items() if a not in ('timestamp', 'kind')}, sort_keys=True)))
    return out


def file_turns(rows_):
    """The user's messages that did not begin a turn, and how many turns began and ended."""
    later, first, began, ended = set(), False, 0, 0
    for r in rows_:
        p = r['payload']; k = p.get('type')
        if r['type'] != 'event_msg': continue
        if k == 'task_started': began += 1; first = True
        if k in ('task_complete', 'turn_aborted'): ended += 1
        if k == 'item_completed' and p['item'].get('type') == 'UserMessage':
            if not first: later.add(p['item'].get('client_id') or p['item'].get('id'))
            first = False
    return later, began, ended


class Walk:
    def __init__(self, plan):
        p = self.plan = plan; self.t = p['transport']; cody_lib.bad.clear()
        self.r = WalkRig('walk-%s-%s-%s%s' % (self.t, p['ids'], p['seed'], ''.join(p['opts'])), p['ids'], p['opts'])
        self.id = self.reader = self.judge = None; self.events = []; self.joined = False; self.excused = set(); self.began = time.time(); self.sent = []; self.stopped_it = False; self.downs = []

    def note(self, what): self.events.append('%.1f %s' % (time.time() - self.began, what))

    def rows(self):
        f = rollouts(self.r)
        try: return rows(f[-1]) if f else []
        except ValueError: return []

    def rest(self, wait=45):
        """The agent is at rest: its turns are over in the file, and nothing changes any more."""
        end, last, since = time.time() + wait, None, time.time()
        while time.time() < end:
            mode = self.r.row(self.id).get('mode')
            if mode == 'approval': self.approve()
            _, began, ended = file_turns(self.rows())
            now = (mode, sum(os.path.getsize(f) for f in rollouts(self.r)))
            quiet = mode in ('stopped', None) or mode in ('input', 'idle')
            if now != last or not quiet: last, since = now, time.time()
            # A turn that was killed with its agent has no end.
            if quiet and time.time() - since > (1.2 if ended >= began > 0 or mode in ('stopped', None) else 4): return mode
            time.sleep(.15)
        print('note not at rest: mode %s, %s turns began, %s ended; %s' % (mode, began, ended, ' | '.join(self.events))); return mode

    def approve(self):
        try: self.r.bus('sessions.approve', {'sessionId': self.id, 'decision': 'yes' if random.Random(len(self.events)).random() < .7 else 'no'}); self.note('approved')
        except Exception as e: self.note('approve refused ' + str(e)[:80])

    def outside(self, method):
        """To Codex's app-server itself, as its terminal does."""
        port = next(m.group(1) for m in (re.search(r'app-server --listen ws://127.0.0.1:(\d+)', c) for _, c in self.r.agents()) if m)
        turn = [x['payload']['turn_id'] for x in self.rows() if x['payload'].get('type') == 'task_started'][-1]
        thread = self.rows()[0]['payload']['id']
        with connect('ws://127.0.0.1:%s' % port, proxy=None, max_size=None) as ws:
            ws.send(json.dumps({'id': 1, 'method': 'initialize', 'params': {'clientInfo': {'name': 'term', 'version': '1'}}})); ws.recv(timeout=5)
            ws.send(json.dumps({'method': 'initialized'}))
            ws.send(json.dumps({'id': 2, 'method': method, 'params': {'threadId': thread, 'turnId': turn}})); time.sleep(.3)

    def act(self, op, arg):
        r = self.r
        if op in ('int', 'xint', 'awayint', 'esc', 'agentkill', 'bothkill', 'term'): self.stopped_it = True
        if op in ('kill', 'term', 'awayint', 'bothkill'):
            self.joined = True; self.downs.append(time.time()); self.note('%s, away %s' % (op, arg))
            if op == 'term':
                try: r.stop()
                except subprocess.TimeoutExpired: check(self.name + ': the engine ends when asked', '      not within 30 s'); r.kill()
            else: r.kill()
            if op == 'awayint':
                try: self.outside('turn/interrupt'); self.note('interrupt from outside')
                except Exception as e: self.note('outside: ' + repr(e)[:90])
            if op == 'bothkill': self.act('agentkill', None)
            time.sleep(arg or 0); r.start(); self.note('up')
        elif op == 'say':
            try:
                if r.row(self.id).get('mode') in ('stopped', None): r.launch('codex', arg, resume=self.id, transport=self.t, **self.mode); self.note('resumed with %r' % arg[:30])
                else: r.say(self.id, arg); self.note('say %r' % arg[:30])
                self.sent.append(arg.strip())
            except Exception as e: self.note('say refused ' + str(e)[:90])
        elif op == 'int':
            try: r.bus('sessions.signal', {'sessionId': self.id, 'signal': 'SIGINT'}); self.note('interrupt')
            except Exception as e: self.note('interrupt refused ' + str(e)[:90])
        elif op == 'xint':
            try: self.outside('turn/interrupt'); self.note('interrupt from outside')
            except Exception as e: self.note('outside: ' + repr(e)[:90])
        elif op == 'esc': self.note('escape %s' % r.http('POST', '/sessions/%s/input' % self.id, {'text': '\x1b'})[0])
        elif op == 'type':
            a = r.http('POST', '/sessions/%s/input' % self.id, {'text': arg}); time.sleep(.25)
            b = r.http('POST', '/sessions/%s/input' % self.id, {'text': '\r'}); self.note('typed %r %s %s' % (arg, a[0], b[0])); self.sent.append(arg)
        elif op == 'agentkill':
            for pid, _ in r.agents():
                try: os.kill(pid, 9)
                except OSError: pass
            self.note('agent killed')

    def until(self, when, seen):
        if when == 'soon': return
        if not isinstance(when, str): time.sleep(max(0, self.began + when - time.time())); return
        end = time.time() + 6
        while time.time() < end:
            kinds = [x['payload'].get('type') for x in self.rows()[seen:]]
            if when == 'start' and 'task_started' in kinds: return
            if when == 'end' and ('task_complete' in kinds or 'turn_aborted' in kinds): return
            if when == 'call' and kinds.count('function_call') > kinds.count('function_call_output'): return
            if when == 'end' and self.r.row(self.id).get('mode') == 'approval': self.approve()
            time.sleep(.01)

    def compare(self, when):
        """Against the import. What is allowed to differ (see BRIEF) is told, not failed."""
        get = lambda: flat(whole(self.r, self.id))
        want = flat(self.judge.says(self.id)); end = time.time() + 5
        while True:
            chat = get(); why, allowed = self.differ(chat, want)
            if not why or time.time() > end: break
            time.sleep(.5); want = flat(self.judge.says(self.id))
        ok = check('%s %s %s' % (self.name, when, '(allowed: %s)' % '; '.join(allowed) if allowed else ''), why)
        # The import is what the file says, by this script's own reader.
        kinds = {'user_message': 'U', 'assistant_text': 'A'}
        tail = lambda l: [(k, t.strip()[-60:]) for k, t in l]
        file_calls = [(x['payload']['call_id'], json.loads(x['payload']['arguments']).get('cmd')) for x in self.rows() if x['payload'].get('type') == 'function_call' and x['payload'].get('name') == 'exec_command']
        import_calls = [(i, json.loads(t.split(' ', 1)[1]).get('command')) for k, i, t in want if k == 'tool_use' and t.startswith('shell ')]
        if file_calls != import_calls: check('%s %s: the import has the calls of the file' % (self.name, when), '      file %s\n      import %s' % (file_calls, import_calls))
        answered = [x[1] for x in want if x[0] == 'tool_result']
        if self.r.ids == 'unique' and len(set(answered)) != len(answered): check('%s %s: a result once' % (self.name, when), '      import: twice %s' % [a for a in set(answered) if answered.count(a) > 1])
        mine = tail((k, t) for k, t in of_file(self.r, rollouts(self.r)[-1]) if k in 'UA'); theirs = tail((kinds[k], t) for k, _, t in want if k in kinds)
        same = len(mine) == len(theirs) and all(a == b or a[0] == b[0] == 'U' and a[1].endswith(b[1].strip()) for a, b in zip(mine, theirs))
        if not same: check('%s %s: the import is what the file says' % (self.name, when), diff(theirs, mine, True))
        if self.reader:
            # A session that is over is read again when it is opened; nobody tells a window of it.
            if self.r.row(self.id).get('mode') in ('stopped', None): self.reader.get()
            end = time.time() + 3
            while True:
                with self.reader.lock: got = flat(self.reader.items)
                if got == chat or time.time() > end: break
                time.sleep(.2); chat = get()
            if got != chat: check('%s %s: a reader of the stream has the chat' % (self.name, when), self.show(got, chat, 'chat', 'reader') + '\n      now %.1f, ' % (time.time() % 1000) + ' / '.join(self.reader.log[-12:]))
            for k, (a, b) in self.reader.twice.items():
                if b - a > .5: print('note a reader saw %s twice for %.1f s' % (k, b - a))
            self.reader.twice.clear()
            for x in self.reader.seen: print('note reader %s: %s' % (when, x))
            self.reader.seen.clear()
        self.last = get(); return ok

    def show(self, got, want, a='import', b='chat'):
        import difflib
        s = lambda l: ['%-14s %-14s %s' % (k, str(i)[-14:], t[:110].replace('\n', '|')) for k, i, t in l]
        return '\n'.join('      ' + l for l in difflib.unified_diff(s(want), s(got), a, b, lineterm='', n=2))

    def calls_joined(self):
        """The calls of turns in which an engine went: (id, mark)."""
        from datetime import datetime
        out, turn, t0 = set(), [], 0
        for x in self.rows():
            k = x['payload'].get('type'); t = datetime.fromisoformat(x['timestamp'].replace('Z', '+00:00')).timestamp()
            if k == 'task_started': turn, t0 = [], t
            if k == 'function_call': turn.append((x['payload']['call_id'], mark(x['payload']['arguments'])))
            if k in ('task_complete', 'turn_aborted'):
                if any(t0 - .2 < d < t + .2 for d in self.downs): out |= set(turn)
                turn = []
        return out | (set(turn) if any(d > t0 - .2 for d in self.downs) else set())

    def differ(self, chat, want):
        allowed = []; chat, want = list(chat), list(want)
        if chat == want: return '', []
        raw = self.show(chat, want); later = file_turns(self.rows())[0]
        # Two calls side by side.
        def pairs(l):
            i = 0
            while i < len(l):
                j = i
                while j < len(l) and l[j][0] in ('tool_use', 'tool_result') and re.search(r'm-\d+-[pq]', l[j][2]): j += 1
                if j > i + 1: l[i:j] = sorted(l[i:j], key=str)
                i = max(j, i + 1)
        pairs(chat); pairs(want)
        # A call nobody is told of, in a turn nobody missed anything of.
        aborted = {x[1] for x in want if x[0] == 'tool_result' and 'aborted by user' in x[2]}     # one that had not begun: nobody is told of it either
        fo = [x for x in want if x[0] == 'tool_use' and ('m-fo-' in x[2] or x[1] in aborted) and x not in chat]
        joined_ = self.calls_joined(); fo = [x for x in fo if (x[1], re.search(r'm-(fo-)?[\w-]+', x[2]).group(0)) not in joined_]
        if fo:
            allowed.append('%d calls only in the file' % len(fo))
            at = [i for i, x in enumerate(want) if x in fo]
            gone = {x[1] for x in fo}
            want = [x for i, x in enumerate(want) if x not in fo and not (x[0] == 'tool_result' and x[1] in gone and ('m-fo' in x[2] or 'aborted by user' in x[2]))]
        # Only heard live: a reply that was cut off, an error. Not a whole one a second time.
        ids = {x[1] for x in want}; count = lambda l, x: sum(y[0] == x[0] and y[2] == x[2] for y in l); bad_ = []
        for x in list(chat):
            if x[1] is None and '⚠️' in x[2] and x not in want: allowed.append('error, live only'); chat.remove(x)
            elif x[0] in ('assistant_text', 'reasoning') and x[1] not in ids:
                if count(want, x) and count(chat, x) > count(want, x) and not later and not self.stopped_it: bad_.append('whole and only in the chat: %s' % (x,))
                at = chat.index(x); wholes = [i for i, y in enumerate(chat) if y[0] == x[0] and y[1] in ids and y[2].startswith(x[2]) and len(y[2]) > len(x[2])]
                if wholes and at > max(wholes) and not any(y[0] == 'user_message' for y in chat[max(wholes):at]): allowed.append('BEHIND ITS WHOLE')
                allowed.append('only in the chat: %s %r' % (x[0], x[2][:40])); chat.remove(x)
            elif x[0] not in ('assistant_text', 'reasoning', 'user_message', 'tool_use', 'tool_result'):
                if x not in want: allowed.append('%s %s' % (x[0], x[2][:60]))
                elif x[0] == 'decision' and want.count(x) != chat.count(x): bad_.append('decision %s times, import %s: %s' % (chat.count(x), want.count(x), x[2][:80]))
                elif x[0] != 'decision': continue
                chat.remove(x)
        want = [x for x in want if x[0] != 'decision']
        # A message that was lost with an engine or an agent: no more of them than were sent.
        for x in [x for x in chat if x[0] == 'user_message' and x[1] not in ids]:
            if count(chat, x) <= self.sent.count(x[2]): allowed.append('not in the file: %r' % x[2][:30]); chat.remove(x)
        if chat != want:    # Steered ones.
            a, b = [[x for x in l if x[1] in later and x[0] == 'user_message'] for l in (chat, want)]
            if a and sorted(a) == sorted(b):
                allowed.append('%d steered' % len(a)); chat, want = [x for x in chat if x not in a], [x for x in want if x not in b]; pairs(chat); pairs(want)
        def runs(l):    # a result among calls that ran side by side: not past a word
            out, run = [], []
            for x in l + [('end', '', '')]:
                if x[0] in ('tool_use', 'tool_result'): run.append(x); continue
                out += [y for y in run if y[0] == 'tool_use']
                out += sorted(y for y in run if y[0] == 'tool_result'); run = []; out.append(x)
            return out
        if chat != want and runs(chat) == runs(want): allowed.append('results among calls side by side'); chat = want
        return ('' if chat == want and not bad_ else '\n'.join('      ' + x for x in bad_) + (self.show(chat, want) or raw)), allowed

    def run(self):
        p, r = self.plan, self.r; self.name = ' '.join([self.t, p['ids'], str(p['seed'])] + p['opts'])
        json.dump(p, open(r.root + '/plan.json', 'w'), indent=1)
        r.start(); self.judge = Judge(r)
        self.mode = mode = dict(skipPermissions=False, permissionMode='ask') if 'perm' in p['opts'] else {}
        for q, turn in enumerate(p['turns'], 1):
            self.events, self.joined = [], False; seen = len(self.rows())
            if self.id is None:
                self.id = r.launch('codex', turn['send'], transport=self.t, **mode); self.sent.append(turn['send'].strip()); self.reader = Reader(r, self.id); self.reader.start()
                end = time.time() + 30
                while not self.rows() and time.time() < end: time.sleep(.05)
                self.began = time.time()
            else:
                time.sleep(turn.get('pause', 0)); self.began = time.time()
                self.act('say', turn['send']); self.began = time.time()
            for when, op, arg in turn['events']: self.until(when, seen); self.act(op, arg)
            self.rest()
            if not self.compare('turn %d' % q): print('      turn: %r\n      events: %s' % (turn['send'], ' | '.join(self.events)))
            for how in turn.get('rest', []):
                before = self.last; self.act(how, 0); time.sleep(1.5); self.rest(15); now = flat(whole(r, self.id))
                # A command that still ran ends with the agent, or by itself.
                was = [x for x in before]; new = [x for x in now if x not in was]
                if all(x[0] == 'tool_result' for x in new) and [x for x in now if x not in new] == was: before = now
                if now != before: check('%s turn %d: nothing changes by a %s at rest' % (self.name, q, how), self.show(now, before, 'before', 'after'))
        self.joined = True
        if r.row(self.id).get('mode') not in ('stopped', None): r.end(self.id); time.sleep(1)
        self.compare('stopped'); self.act('kill', 0); time.sleep(.5); self.compare('started again')
        self.act('say', 'TOOL echo m-1\nSAY ok'); time.sleep(1.5); self.rest(); self.compare('resumed')
        check('%s: no panic' % self.name, '\n'.join(re.findall(r'.*panicked.*', open(r.root + '/serve.log').read())))
        print('%s: %d bad, %d resets, %d whole reads' % (self.name, len(bad), self.reader.resets, self.reader.whole))

    def close(self):
        if self.reader: self.reader.over = True
        if self.judge: self.judge.close()
        self.r.close()
        if self.judge and not bad: shutil.rmtree(self.judge.root, ignore_errors=True); shutil.rmtree(self.r.root, ignore_errors=True)


if __name__ == '__main__':
    a = sys.argv[1:]
    plan = json.load(open(a[1])) if a[0] == 'plan' else make(a[0], a[1], int(a[2]), int((a[3:] or ['4'])[0]), tuple(a[4:]))
    for q, turn in enumerate(plan['turns'], 1): print('plan %d: %r %s rest %s' % (q, turn['send'], json.dumps(turn['events']), turn.get('rest')))
    w = Walk(plan)
    try: w.run()
    finally: w.close()
    sys.exit(bool(bad))
