"""What the scripts here share: a Claude terminal whose row, hooks, own status file and model are watched."""
import sys, base64
sys.path.insert(0, '/home/user/rev/clara')
from clib import *
WORKING = ('responding', 'approval', 'question')


class ERig(CRig):
    """update: an orderly stop leaves the agents running, as an update does."""
    def __init__(self, name, retries=None, settings=None, **more):
        self.extra = {} if retries is None else {'CLAUDE_CODE_MAX_RETRIES': str(retries)}
        super().__init__(name + '-' + BUILD, **more); self.seen = []; self.says = []; self.rows = None; self.over = False
        if settings:
            p = self.home + '/.claude/settings.json'; s = json.load(open(p)); s.update(settings); json.dump(s, open(p, 'w'))
    def env(self): return dict({k: v for k, v in super().env().items() if not k.startswith('CCR_')}, WORKSPACER_AGENT_SHIM='detach', **self.extra)   # CCR_*: this machine's own sign-in
    def start(self, *a, **k):
        if not self.fake or self.fake.poll() is not None: self.fake = subprocess.Popen(['python3', os.path.dirname(os.path.abspath(__file__)) + '/model.py', str(self.model), self.log])
        return super().start(*a, **k)
    def close(self): self.over = True; time.sleep(.3); super().close()
    def compacts(self, **rule): json.dump(rule, open(self.log + '.compact', 'w'))
    def down(self, how, gap=2):
        """The engine goes (kill -9, or stops as for an update), is away for `gap` s and comes back."""
        self.kill() if how == 'kill' else self.stop(); self.note('down ' + how); time.sleep(gap); self.start(); self.note('up')
    def note(self, what): print('  %7.1f %s' % (time.time() - self.began, what), flush=True)
    def raw(self, id, bytes_): return self.http('POST', '/sessions/%s/input' % id, {'bytes_b64': base64.b64encode(bytes_).decode(), 'newline': False})
    def esc(self, id): self.note('esc'); return self.raw(id, b'\x1b')
    def interrupt(self, id): self.note('interrupt'); return self.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'})

    def watch(self, id):
        """Every 0.1 s the row's mode, every 20 ms what Claude says of itself."""
        self.id = id; self.began = time.time(); self.seen, self.says, self.others = [], [], []
        def modes():
            last = None
            while not self.over:
                try: row = self.http('GET', '/sessions/' + id, timeout=3)[1]; now = (row.get('mode'), row.get('compacting'), row.get('last_event')) if isinstance(row, dict) else ('?',) * 3
                except Exception: now = ('down', None, None)
                if now != last: self.seen.append((time.time(), *now)); last = now
                time.sleep(.1)
        def own():
            last = {}
            while not self.over:
                for f in glob.glob(self.home + '/.claude/sessions/*.json'):
                    try: text = open(f).read(); v = json.loads(text)
                    except (OSError, ValueError): continue
                    
                    if f not in last:
                        try: who = open('/proc/%s/cmdline' % os.path.basename(f)[:-5], 'rb').read().replace(b'\0', b' ').decode()
                        except OSError: who = 'gone'
                        self.others.append((time.time(), os.path.basename(f), str(v.get('sessionId'))[:8], v.get('kind'), v.get('entrypoint'), re.sub(r'\S*/(?=[^/\s]+(\s|$))', '', who)[:260]))
                    if last.get(f) != text: last[f] = text; self.says.append((time.time(), os.path.basename(f), v))
                time.sleep(.02)
        for f in (modes, own): threading.Thread(target=f, daemon=True).start()

    def own(self, v=None):
        """What the terminal's own process says last (`says` of it alone: mine())."""
        m = self.mine(); return m[-1][2].get('status') if m else None
    def mine(self):
        first = next((f for t, f, v in self.says if v.get('sessionId')), None); gone = {f for t, f, v in self.says if f != first}
        return [x for x in self.says if x[1] not in gone] if first else []

    def hooks(self):
        try:
            c = sqlite3.connect('file:%s/data/state.db?mode=ro' % self.root, uri=True); r = c.execute('select timestamp, event_type, payload_json from events where session_id=? order by id', (self.id,)).fetchall(); c.close()
            return [(t, e, json.loads(p)) for t, e, p in r]
        except sqlite3.Error as e: return [(0, repr(e), {})]
    def made(self): return [(t, e, p['missed_interrupt']) for t, e, p in self.hooks() if 'missed_interrupt' in p]
    def path(self): return self.row(self.id).get('transcript_path') or (self.rowdb(self.id) or {}).get('transcript_path')
    def last_rows(self, n=5):
        try: return open(self.path()).read().splitlines()[-n:]
        except (OSError, TypeError) as e: return [repr(e)]

    def story(self, since=0):
        """Modes, own states and made ends, in the order of time."""
        out = [(t, 'row    %s%s (%s)' % (m, ' compacting' if c else '', e)) for t, m, c, e in self.seen] + [(t, 'claude %s %s' % (f, {k: v.get(k) for k in ('status', 'waitingFor', 'statusUpdatedAt') if k in v})) for t, f, v in self.says]
        for t, what in sorted(out):
            if t >= since: print('     %7.1f %s' % (t - self.began, what))
        for t, f, sid, *more in self.others: print('     process %7.1f %s conversation %s (this one: %s) %s' % (t - self.began, f, sid, self.id[:8], more))
        print('     made here:', self.made())

    def rested(self, a, b):
        """Times outside a working mode in [a, b] (not while the engine is down), longer than 0.3 s."""
        out = []
        for (t, m, *_), nxt in zip(self.seen, self.seen[1:] + [(time.time(), None)]):
            s, e = max(t, a), min(nxt[0], b)
            if e - s > .3 and m not in WORKING + ('down', '?'): out.append((round(s - self.began, 1), round(e - s, 1), m))
        return out
    def at_work(self, a, b):
        """When Claude says itself that it is busy (any of its processes)."""
        spans, busy, since = [], {}, None
        for t, f, v in self.says:
            busy[f] = v.get('status') not in ('idle', None)
            if any(busy.values()) and since is None: since = t
            elif not any(busy.values()) and since is not None: spans.append((since, t)); since = None
        if since is not None: spans.append((since, time.time()))
        return [(max(s, a), min(e, b)) for s, e in spans if min(e, b) > max(s, a)]

    def type_in(self, data):
        """Bytes into the agent's terminal while no engine is there: through the shim's own end of it."""
        import ctypes; libc = ctypes.CDLL(None, use_errno=True); env = ('HOME=' + self.home).encode()
        for p in filter(str.isdigit, os.listdir('/proc')):
            try:
                if b'wks-shim' not in open('/proc/%s/cmdline' % p, 'rb').read() or env not in open('/proc/%s/environ' % p, 'rb').read().split(b'\0'): continue
                for fd in os.listdir('/proc/%s/fd' % p):
                    if 'ptmx' in os.readlink('/proc/%s/fd/%s' % (p, fd)):
                        mine = libc.syscall(438, os.pidfd_open(int(p)), int(fd), 0)
                        if mine >= 0: os.write(mine, data); os.close(mine); self.note('typed %r while no engine is there' % data); return True
            except OSError: continue
        raise RuntimeError('no terminal found')
    def screen(self, n=1500):
        out = self.http('GET', '/sessions/%s/output' % self.id, raw=True)[1]; return out[-n:] if isinstance(out, str) else str(out)[-n:]

    def until_mode(self, wait, *modes): return until(lambda: self.row(self.id).get('mode') in modes, wait, .05) is True

    def arrives(self, s, wait=25, lines=(), resend=False):
        """The next message: reaches the model once and unchanged, is in the chat once."""
        w, text = s.prompt(list(lines)); self.note('send ' + w + ' (row %s)' % self.row(self.id).get('mode')); say = self.say(self.id, text)
        return self.came(w, text, wait, say)
    def came(self, w, text, wait=25, told=None):
        mark = 'ask-' + w; main = lambda: [r for r in self.requests() if r['tools'] and not r['answer'].get('compaction')]
        ok = until(lambda: any('said-' + w in str(r['answer'].get('text')) for r in main()), wait) is True
        if not ok: return say_(False, 'the next message reaches the model', [told, 'row', self.row(self.id).get('mode')])
        self.has(self.id, 'said-' + w, 10); time.sleep(.5)
        # As Claude itself wrote it down (what it says to the model beside a message is its own), and how often the model has it.
        rows = [json.loads(l) for l in self.last_rows(10 ** 6)]; text_of = lambda c: c if isinstance(c, str) else '\n'.join(p.get('text') or '' for p in c or [] if isinstance(p, dict))
        given = [text_of(r['message']['content']).strip() for r in rows if r.get('type') == 'user' and not r.get('isMeta') and mark in text_of((r.get('message') or {}).get('content'))]
        n = sum(t.count(mark) for role, t in main()[-1]['turns'] if role == 'user'); say_(given == [text] and n == 1, 'once and unchanged at the model', [given, '%d times' % n]); clean = given
        shown = [t for k, t in self.chat(self.id) if 'user' in k and mark in str(t)]
        return say_([str(t).strip() for t in shown] == [text], 'once in the chat', shown) and clean == [text]


def finish(rig, name):
    """From a `finally`: a script that broke off has not held, whatever it checked before."""
    e = sys.exc_info()[1]
    if e is not None and not isinstance(e, SystemExit): import traceback; traceback.print_exc(); FAILS.append('BROKE OFF: %r' % e)
    elif isinstance(e, SystemExit): FAILS.append('BROKE OFF: ended from outside')
    rig.close(); print('%s %s: %s' % (name, BUILD, 'all held' if not FAILS else '%d FAILED: %s' % (len(FAILS), FAILS)), flush=True); sys.exit(bool(FAILS))
