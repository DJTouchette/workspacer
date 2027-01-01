#!/usr/bin/env python3
"""walk2.py for 7a6f29bd3 (p4) and later, with a model that asks for more: results stand behind their calls,
errors are kept, a rewind takes only its own, what was said around a /clear on an older version may be missing, but nothing that was saved.
A random walk over Claude sessions in one folder, checked after every step
against a model of what each chat is to say and what each agent knows.

  walk3.py <seed> [steps] [stream|pty|mixed] [old version: none|c27|d86]
  walk3.py <seed> --steps 'aa.begin.stream aa.clear kill.0 aa.turn'     runs just these (also --steps @file)
  more: --avoid M3,M4,R6   never takes a step that leads to these known findings
        --only op,op       takes only these kinds of steps (and what they need)
        --keep             keeps going after a failure in the same session
        --no-end           leaves out the import into an empty chats.db and the deletes

COV_BIN is the version under test; `old.c27` swaps to rev/bin/c27 on the same root, `new` back.
A step is <session>.<what>[.<how>], or what happens to the engine: kill.<s before the start>,
restart, killdead (engine and agents), old.<build>, new. The steps that were run are printed at
the end, so that a failure can be run again and made smaller (shrink.py does that).

After a failure the session is put aside (a later failure would only be the same one again) and
a fresh one is begun. Each FAIL names the step, and in [..] the finding of the third review it
looks like, or NEW?."""
import argparse, sys
sys.path.insert(0, '/home/user/rev/clara')
from clib import *
import rewinds_lib as L

P = argparse.ArgumentParser(); P.add_argument('seed', type=int); P.add_argument('rest', nargs='*'); P.add_argument('--steps'); P.add_argument('--avoid', default=''); P.add_argument('--only', default=''); P.add_argument('--keep', action='store_true'); P.add_argument('--no-end', action='store_true')
A = P.parse_args(); count = int((A.rest[:1] or ['22'])[0]); how = (A.rest[1:2] or ['mixed'])[0]; oldv = (A.rest[2:3] or ['none'])[0]
R = random.Random(A.seed * 7919 + {'stream': 1, 'pty': 2, 'mixed': 3}[how] + {'none': 0, 'c27': 10, 'd86': 20}[oldv])
avoid = set(filter(None, A.avoid.split(','))); only = set(filter(None, A.only.split(',')))
NEWBIN = rig_module.BIN; CAP = 3                                    # sessions that run at once
rig = CRig('walk3-%d-%s-%s-%s' % (A.seed, how, oldv, os.path.basename(NEWBIN))); L.rig = rig
ASKED, GIVEN = re.compile(r'(?:ask|bad)-[a-z]+-\d+x'), re.compile(r'(?:tool|kid)-[a-z]+-\d+x'); WORD = re.compile(r'(?:tool|kid)-([a-z]+-\d+x)'); NOTICE = 'A part of this chat may be missing'
trace, sessions, problems = [], [], []; now = {'build': 'new', 'n': 0, 'step': ''}


class Skip(Exception): """A step that does not apply here."""


class Entry:
    """A message, and what it led to in the chat."""
    opt = frozenset()                                               # tokens that may be missing, but not stand elsewhere
    def __init__(self, w, conv, *tokens, old=False): self.w, self.conv, self.tokens, self.old = w, conv, list(tokens), old; self.free = self.overlap = self.copied = False
    def known(self): return [t for t in self.tokens if t.startswith(('ask-', 'said-'))]


class Conv:
    """One of the agent's own conversations: a file of its."""
    def __init__(self, id=None, loose=False): self.id, self.since, self.loose, self.hand = id, [], loose, []; self.all = []   # all: its present branch, also from before a /compact
    def copy(self, id=None): c = Conv(id, self.loose); c.since, c.hand, c.all = list(self.since), list(self.hand), list(self.all); return c


class Sess:
    def __init__(self, name, transport):
        self.name, self.transport, self.n, self.id = name, transport, 0, None
        self.cur = Conv(); self.convs = [self.cur]; self.chat, self.kids = [], []; self.alive = True; self.aside = None; self.did = []
        self.virgin = True; self.forkof = None; self.allhand = set(); self.unsure = None; self.gone = set(); self.noticed = False; self.anyorder = 0; self.handerrs = 0; self.oldwords = self.oldclear = self.cleared = self.forked = False; self.bare = self.terminal_before = False; self.oldclears = 0
        sessions.append(self)

    # -- what is there ---------------------------------------------------------
    def tokens(self, items=None):
        out, calls = [], {}
        for i in rig.items(self.id) if items is None else items:
            t = i.get('text') if isinstance(i.get('text'), str) else i.get('content') if isinstance(i.get('content'), str) else json.dumps(i.get('content') or '')
            if i['kind'] == 'user_message': out += ASKED.findall(t)
            elif i['kind'] == 'error' or i['kind'] == 'assistant_text' and 'API Error' in t: out.append('ERR')
            elif i['kind'] == 'assistant_text': out += SAID.findall(t)
            elif i['kind'] == 'tool_use':
                w = WORD.findall(json.dumps(i.get('input')))
                if w: calls[i['id']] = w[0]; out.append('call-' + w[0])
            elif i['kind'] == 'tool_result' and i.get('tool_use_id') in calls: out.append('res-' + calls[i['tool_use_id']])
            elif i['kind'] == 'assistant_notice' and NOTICE in t: self.noticed = True
        return out

    def notices(self): return [x for r in rig.requests()[-6:] for role, t in r['turns'][-1:] for x in GIVEN.findall(t)]
    def row(self): return rig.row(self.id)
    def file(self): return os.path.basename(str(self.row().get('transcript_path')))[:-6]

    # -- what should be --------------------------------------------------------
    def wrong(self, got):
        """None, or what is wrong with the chat `got`."""
        hand = self.allhand
        twice = sorted({t for t in got if t != 'ERR' and got.count(t) > 1})
        if twice: return 'doubled %s' % twice
        got = [t for t in got if t not in hand]                     # what was said by hand may be shown or not
        must = [t for e in self.chat if not e.free for t in e.tokens if t not in e.opt or t in got]; may = {t for e in self.chat for t in e.tokens}
        foreign = [t for t in got if t not in may and t != 'ERR']
        if foreign: return 'foreign %s' % foreign
        lost = [t for t in must if t not in got]
        if lost: return 'lost %s' % lost
        errs = [sum(e.tokens.count('ERR') for e in self.chat), got.count('ERR')]
        free = any(e.free for e in self.chat); got = [t for t in got if t in must]
        if self.handerrs or any(e.free and 'ERR' in e.tokens for e in self.chat): got, must = ([t for t in x if t != 'ERR'] for x in (got, must))
        if not errs[0] <= errs[1] <= errs[0] + self.handerrs and not (free and errs[1] <= errs[0] + self.handerrs): return 'errors %d, should be %d' % (errs[1], errs[0])
        for a, b in zip(self.chat, self.chat[1:]):                  # a message sent into a turn may stand before its answer
            if b.overlap and b.tokens and b.tokens[0] in got and a.tokens[-1] in got:
                i, j = got.index(b.tokens[0]), got.index(a.tokens[-1])
                if i < j: got.insert(j, got.pop(i))
        if got == must: return None
        if self.oldclear or self.anyorder:                           # words of two versions: each conversation in order is enough
            at = {t: n for n, t in enumerate(got)}
            for c in {id(e.conv): e.conv for e in self.chat}.values():
                mine = [at[t] for e in self.chat if e.conv is c and not e.free for t in e.tokens if t != 'ERR' and t in at]
                if mine != sorted(mine): break
            else:
                mine = [at[t] for e in self.chat if not e.old and not e.free for t in e.tokens if t != 'ERR' and t in at]
                if mine == sorted(mine) or self.anyorder:
                    if self.anyorder == 1: self.anyorder = 2; print('  .. %s: the import has its conversations in another order than they were said in (later)' % self.name, flush=True)
                    return None
        return 'ORDER %s, should be %s' % (got, must)

    def look(self, when, wait=8):
        end = time.time() + wait
        while True:
            got = self.tokens(); bad = self.wrong(got)
            if not bad or time.time() > end: break
            time.sleep(.3)
        if bad and bad.startswith('lost') and self.oldclear and now['build'] == 'new':
            # 27cf9aa59 and d86be390 make a session of its own of what a cleared terminal goes on with. Words that one shows
            # leave this chat at a resume; main's chat lacks them then too (upgrade.py pty on c27). They have to stand there, in order.
            ids = {s.id for s in sessions}; more = {r['session_id']: [w for k, t in rig.chat(r['session_id']) for w in words(k, str(t))] for r in rig.http('GET', '/sessions')[1] if r['session_id'] not in ids}
            gone_ = [t for e in self.chat if not e.free for t in e.tokens if t not in e.opt and t not in got]; its = next((x for x, ws in more.items() if [w for w in ws if w in gone_] == gone_), None)
            if gone_ and its:
                for e in self.chat:
                    if set(e.tokens) & set(gone_): e.free = True
                print('  .. %s: %s left for the session the old version made of them, %s, which shows them' % (self.name, gone_, its[:8]), flush=True); bad = self.wrong(got)
        return fail(self, 'chat %s' % when, bad + ' | files ' + str(self.disk()), 'chat') if bad else True

    def disk(self):
        mine = {w for e in self.chat for w in e.tokens}; return {k[:8]: [x for x in v if x in mine] for k, v in rig.files().items() if set(v) & mine}

    def look_kids(self, when, wait=6):
        """Every subagent's chat is there and says what it said."""
        if not self.kids or self.aside: return True
        # Opening one saves it, so most are not looked at before the session went on elsewhere or ended.
        early = {w for w, e in self.kids if self.alive and e.conv is self.cur and int(w[-3:-1]) % 3}
        def missing():
            out = [w for w, e in self.kids if e in self.chat and w not in early and not (self.oldclear and e.free)]
            for k in self.row().get('subagents') or []:
                if k.get('description') in early: continue
                st, r = rig.http('GET', '/sessions/%s/subagents/%s/conversation' % (self.id, k['id'])); said = [(i['kind'], i.get('text') or '') for i in r.get('items', [])] if st == 200 else []
                for w in list(out):
                    if [x for x, t in said if w in t] == ['user_message', 'assistant_text']: out.remove(w)
                    elif w in str(said): out[out.index(w)] = w + ' ' + str(said)[:200]
            return out
        end = time.time() + wait
        while (bad := missing()) and time.time() < end: time.sleep(.4)
        return fail(self, 'subagent chats %s' % when, 'not there: %s, in the list %s' % (bad, [(k['id'], k.get('description')) for k in self.row().get('subagents') or []]), 'kids') if bad else True

    # -- talking ---------------------------------------------------------------
    def prompt(self, *lines, end=None):
        self.n += 1; w = '%s-%02dx' % (self.name, self.n); return w, '\n'.join([('bad-' if end else 'ask-') + w, *lines, end or 'SAY said-' + w])

    def settle(self, wait=25):
        if self.transport != 'pty': return rig.settled(self.id, wait)
        if rig.settled(self.id, 12) or now['build'] != 'new': return True
        # The turn ended while no engine listened: the row says 'responding' for good (notes.md, N3).
        print('  .. %s is stuck at %r, so it is stopped and resumed' % (self.name, self.row().get('mode')), flush=True); now['stuck'] = now.get('stuck', 0) + 1
        rig.end(self.id); time.sleep(.5); self.chat and (rig.launch('claude', None, resume=self.id, transport='pty'), rig.settled(self.id, 12), time.sleep(1))
    def need(self, ok=True):
        if self.aside or not self.alive or not ok: raise Skip
        self.settle()

    def add(self, w, *tokens):
        e = Entry(w, self.cur, *tokens, old=now['build'] != 'new'); e.free = self.oldclear and e.old; self.chat.append(e); self.cur.since.append(e); self.cur.all.append(e); self.virgin = False
        if e.old: self.oldwords = True
        return e

    def came(self, w, *between, wait=40, check=True):
        wait = 15 if now['build'] != 'new' else wait
        """The answer to w came: where did it go, and did the agent know what it should?"""
        if now['build'] != 'new': self.unsure = None                # its file will tell
        if self.unsure:
            until(lambda: self.sent(w), wait); r = self.sent(w)
            if r and len([x for role, t in r['turns'] for x in words(role, t)]) > 1: self.cur = self.unsure
            self.unsure = None
        before = [t for e in self.cur.since for t in e.known()]; before = [t for c in [self.cur] for t in c.hand] * (not self.cur.loose) + before
        ok = until(lambda: self.sent(w), wait); e = self.add(w, 'ask-' + w, *between, 'said-' + w)
        if not ok and e.old:                                        # the old version's own failure: its words may be anywhere
            print('  .. the old version did not get %s to the agent' % w, flush=True); e.free = True; self.cur.since.remove(e); self.handerrs += 1; self.cur.loose = True; self.alive = self.row().get('mode') not in ('stopped', None); return True
        if not ok and self.forkof and 'No message found' in str(rig.chat(self.id)[-1:]): print('  .. told: the place this unsaid fork was made at was taken back in its source (fork_gone.py)', flush=True); self.aside = 'unsaid'; return True
        if not ok: self.chat.remove(e); self.cur.since.remove(e); return fail(self, 'the message %s' % w, 'never reached the agent; mode %s, chat ends %s' % (self.row().get('mode'), self.tokens()[-5:]), 'undelivered')
        if now['build'] == 'new': rig.has(self.id, 'said-' + w, 12)
        else: time.sleep(.5)
        self.settle(); at = until(lambda: next((k for k, v in rig.files().items() if 'ask-' + w in v), None), 6); known = {c.id: c for c in self.convs if c.id}
        if at and at != self.cur.id:
            if self.cur.id is None and at not in known: self.cur.id = at
            elif at in known and (now['build'] != 'new' or self.oldclear and self.cur.loose): self.cur.since.remove(e); self.cur.all.remove(e); self.cur = known[at]; self.cur.since.append(e); self.cur.all.append(e); e.conv = self.cur; return True
            elif now['build'] != 'new': self.cur.since.remove(e); self.cur.all.remove(e); self.cur = Conv(at, True); self.convs.append(self.cur); self.cur.since.append(e); self.cur.all.append(e); e.conv = self.cur; return True
            elif not self.cur.loose: return fail(self, 'the conversation at %s' % w, 'went on in %s, should in %s; files %s' % (at[:8], (self.cur.id or 'a new one')[:8], self.disk()), 'memory')
            else: self.cur.id = at
        if not check or now['build'] != 'new': return True
        r = self.sent(w); heard = [x for role, t in r['turns'] for x in words(role, re.sub(r'(?s)<local-command-stdout>.*?</local-command-stdout>', '', t))]; should = before + ['ask-' + w]
        good = heard[-len(should):] == should if self.cur.loose else heard == should
        return good or fail(self, 'the memory at %s' % w, 'knew %s, should %s' % (heard, should), 'memory')

    def sent(self, w):
        rs = [r for r in rig.requests() if r['answer'].get('text') == 'said-' + w]; return rs[-1] if rs else None

    def say(self, *lines, between=(), wait=40): w, t = self.prompt(*lines); rig.say(self.id, t); return self.came(w, *between, wait=wait)

    def fresh(self): self.unsure = None; self.cur = Conv(); self.convs.append(self.cur); self.cleared = True

    def typed(self, text, wait=10):
        """Types a command that takes the terminal to another conversation."""
        was = self.file(); rig.say(self.id, text); ok = until(lambda: self.file() != was, wait); time.sleep(.8); self.settle(); return bool(ok)


def fail(s, what, why, kind):
    tag = known(s, kind, why) if s else 'NEW?'; where = 'step %d %s' % (now['n'], now['step'])
    problems.append((tag, where, '%s %s' % (s.name if s else 'engine', what))); print('\nFAIL [%s] %s: %s%s: %s | %s' % (tag, where, s.name + ' ' + s.transport + ' ' if s else '', what, '', str(why)[:1800]), flush=True)
    if s: FAILS.append(what); print('     its steps: %s' % ' '.join(s.did), flush=True)
    if s and not A.keep: s.aside = tag
    return False


def known(s, kind, why):
    """Which finding this looks like (notes.md): by what the session went through."""
    did = [d.split('.')[1] for d in s.did if d[0] != '-']; why = str(why); imported = 'import' in now['step']
    if 'branch' in did and 'rewind' in did[did.index('branch'):]: return 'B1'
    if imported and 'branch' in did and any(c.all and not any(e.conv is c for e in s.chat) for c in s.convs): return 'B2'
    if s.oldclear and kind == 'memory': return 'R3'
    if "lost ['ERR']" in why: return 'E2'
    return 'NEW?'


def agents(s):
    forks = [f.id.encode() for f in sessions if f.id and s in kin(f)]   # a fork's command line names its source too
    for p in filter(str.isdigit, os.listdir('/proc')):
        try: a = open('/proc/%s/cmdline' % p, 'rb').read(); env = open('/proc/%s/environ' % p, 'rb').read()
        except OSError: continue
        if s.id.encode() in a and not any(f in a for f in forks) and ('HOME=' + rig.home).encode() in env and (b'claude' in a or b'wks-shim' in a): yield int(p)


def hand(err):
    """A conversation begun by hand, outside of Workspacer, perhaps with a failed turn in it."""
    h = str(uuid.uuid4()); n = now['hand'] = now.get('hand', 0) + 1; w = 'hand-%02dx' % n
    for text in ['ask-%s\nSAY said-%s' % (w, w)] + ['bad-%s\nFAIL 400' % w] * err:
        subprocess.run([CLI, '--dangerously-skip-permissions', '-p', *(['--session-id', h] if text.startswith('ask') else ['--resume', h]), text], env=rig.env(), cwd=rig.project, capture_output=True, timeout=60, stdin=subprocess.DEVNULL)
    return h, ['ask-' + w, 'said-' + w]


# -- the steps of one session ------------------------------------------------
def begin(s, t): w, text = s.prompt(); s.id = rig.launch('claude', text, transport=t); s.came(w)
def opened(s, t): s.id = rig.launch('claude', None, transport=t); s.settle(); time.sleep(1); s.bare = True
def turn(s): s.need(); s.say()
def tool(s): s.need(); w, t = s.prompt('TOOL echo tool-%s-%02dx' % (s.name, s.n + 1)); rig.say(s.id, t); s.came(w, 'call-' + w, 'res-' + w)
def failed(s, rest=True):
    # Behind an interrupted call Claude sends both messages as one, and the stand-in model reads the first.
    s.need(not s.chat or s.chat[-1].tokens[-1][:4] in ('said', 'ERR')); w, t = s.prompt(end='FAIL 400'); n = s.tokens().count('ERR'); rig.say(s.id, t); s.add(w, 'bad-' + w, 'ERR'); until(lambda: s.tokens().count('ERR') > n, 12, .05); rest and s.settle()
def fails(s, n): s.need(not s.chat or s.chat[-1].tokens[-1][:4] in ('said', 'ERR')); [failed(s) for _ in range(int(n))]
def faildead(s, n):
    """An answer, failures right behind it, and a kill of engine and agent at once."""
    s.need(now['build'] == 'new' and s.transport == 'stream'); s.say(); w = s.chat[-1].w
    for _ in range(int(n)): failed(s, rest=False)
    rig.kill(); dead(s); rig.start(); time.sleep(1.5); s.alive = False
def cut(s, how):
    """A call that is running when its agent ends: stopped by its user, killed, or both engine and agent are."""
    s.need(now['build'] == 'new'); w, t = s.prompt('TOOL sleep 30; echo tool-%s-%02dx' % (s.name, s.n + 1)); rig.say(s.id, t); ok = until(lambda: 'call-' + w in s.tokens(), 12); time.sleep(.8)
    if how == 'end': rig.end(s.id)
    elif how == 'agent': dead(s)
    else: rig.kill(); dead(s); rig.start()
    until(lambda: s.row().get('mode') in ('stopped', None), 15); time.sleep(1); e = s.add(w, 'ask-' + w, 'call-' + w, 'res-' + w); e.opt = {'res-' + w}; s.alive = False
def kid(s, more=()):
    return 'CALL Agent ' + json.dumps({'description': 'kid-%s-%02dx' % (s.name, s.n + 1), 'prompt': '\n'.join([*more, 'SAY kid-%s-%02dx' % (s.name, s.n + 1)]), 'subagent_type': 'general-purpose', 'run_in_background': False})
def sub(s, more=()):
    s.need(now['build'] == 'new'); w, t = s.prompt(kid(s, more)); rig.say(s.id, t); yield w
    # Claude runs a terminal's subagents in the background: there its words are in no call's result, and a notice comes later.
    pty = s.transport == 'pty'; good = s.came(w, 'call-' + w, 'res-' + w, wait=50)
    if pty and good: until(lambda: 'kid-' + w in s.notices(), 10); time.sleep(.5); s.settle()
    if good: s.kids.append(('kid-' + w, s.chat[-1]))
def subagent(s): list(sub(s))
def subkill(s, gap): [(time.sleep(float(gap)), rig.restart()) for w in sub(s, ['TOOL sleep 1', 'SLOW 1'])]
def interrupt(s, gap):
    # A terminal interrupted in a tool call never gets to its prompt again (notes.md, N1), so there it is a slow answer.
    s.need(); w, t = s.prompt('TOOL sleep 8; echo tool-%s-%02dx' % (s.name, s.n + 1) if s.transport == 'stream' else 'SLOW 8'); t += '' if s.transport == 'stream' else ' ' + ' '.join('zz%02d' % i for i in range(40)); rig.say(s.id, t); until(lambda: 'ask-' + w in s.tokens(), 5); time.sleep(float(gap)); rig.bus('sessions.signal', {'sessionId': s.id, 'signal': 'SIGINT'}); s.settle(); time.sleep(1)
    e = s.add(w, 'ask-' + w); e.opt = {'call-' + w, 'res-' + w}; e.tokens += ['call-' + w, 'res-' + w]
    if 'said-' + w in s.tokens(): e.tokens.append('said-' + w)
    else: s.allhand = s.allhand | {'said-' + w}                     # an interrupt that came too late: the answer may come yet
    s.cur.loose = True
def clear(s):
    s.need(); bare = s.virgin
    if s.transport == 'stream' and not s.row().get('transcript_path'): rig.say(s.id, '/clear'); time.sleep(1.5); ok = True
    else: ok = s.typed('/clear', 8)
    if not ok and now['build'] == 'new' and not bare: print('  .. the row names no new file')
    s.fresh()
    if now['build'] != 'new':
        s.oldclear = True; s.cur.loose = True
        # No version recovers what was said around such a /clear (decided 2027-01-01). What was saved before has to stay:
        # all but what the older version heard, and the last words before a kill.
        for e in s.chat: e.free = e.free or e.old or e is max((x for x in s.chat if not x.old), key=s.chat.index, default=None)
        s.oldclears += 1
        if s.transport == 'pty' and s.oldclears > 1: s.aside = 'third'  # known: a second one in one life of an older engine makes a session of its own
        if not until(lambda: s.row().get('mode') not in ('stopped', None), 5): print('  .. to the old version it has ended', end=''); s.alive = False
def clear2(s): clear(s); clear(s)
def clearsay(s, gap):
    """A message right behind a /clear."""
    s.need(now['build'] == 'new'); rig.say(s.id, '/clear'); time.sleep(float(gap)); w, t = s.prompt()
    try: rig.say(s.id, t)
    except Refused as e: s.n -= 1; print('  .. refused, and told so:', str(e)[-90:]); time.sleep(2); s.fresh(); s.settle(); return
    s.fresh(); s.came(w)
def queue(s, n='1'):
    """/clear (or two) behind a running turn, and a message behind that."""
    s.need(now['build'] == 'new'); w, t = s.prompt('SLOW 2'); rig.say(s.id, t); time.sleep(.5); [(rig.say(s.id, '/clear'), time.sleep(.2)) for _ in range(int(n))]; v, u = s.prompt(); rig.say(s.id, u)
    if s.came(w): [s.fresh() for _ in range(int(n))]; s.came(v)
def queuedead(s, gap):
    """/clear and a message behind a running turn; the engine dies, then the agent too; then a start."""
    s.need(now['build'] == 'new'); before = s.cur; w, t = s.prompt('SLOW 2'); rig.say(s.id, t); time.sleep(.6); rig.say(s.id, '/clear'); v, u = s.prompt(); time.sleep(.1); rig.say(s.id, u); time.sleep(float(gap)); rig.kill(); time.sleep(4); dead(s); rig.start(); time.sleep(1.5); s.settle()
    for x in (w, v):                                                # what the agent's files have is to be in the chat
        f = next((k for k, ws in rig.files().items() if 'ask-' + x in ws), None); got = [t + x for t in ('ask-', 'said-') if f and t + x in rig.files()[f]]
        if x == v: s.fresh()
        if got: s.add(x, *got); s.cur.id = s.cur.id or f
        else: print('  .. %s never reached the agent (known: a message before a kill)' % x)
    s.alive = False
    if not until(lambda: s.row().get('mode') in ('stopped', None), 15): fail(s, 'the row of a dead agent', 'still says %s' % s.row().get('mode'), 'row'); return
    if not s.cur.since: s.unsure = before                       # did the /clear come to be? what it knows next will tell
def mid(s, gap):
    """A message into a running turn."""
    s.need(); w, t = s.prompt('SLOW 2'); rig.say(s.id, t); time.sleep(float(gap)); v, u = s.prompt(); rig.say(s.id, u)
    if s.came(w) and s.came(v): s.chat[-1].overlap = True
def saykill(s, gap):
    """A message, and a kill right behind it: lost is allowed if the agent never had it."""
    s.need(now['build'] == 'new'); w, t = s.prompt(); rig.say(s.id, t); time.sleep(float(gap)); rig.restart(); time.sleep(1); s.settle()
    if until(lambda: s.sent(w), 6): s.came(w)
    else: print('  .. %s never reached the agent (known: a message before a kill)' % w); got = [x for x in s.tokens() if x.endswith(w)]; s.chat.append(Entry(w, s.cur, 'ask-' + w)); s.chat[-1].free = True
def killin(s, gap): s.need(now['build'] == 'new'); w, t = s.prompt('TOOL echo tool-%s-%02dx; sleep 1' % (s.name, s.n + 1), 'SLOW 2'); rig.say(s.id, t); until(lambda: 'ask-' + w in s.tokens(), 5); time.sleep(float(gap)); rig.restart(); s.came(w, 'call-' + w, 'res-' + w)
def clearkill(s, gap):
    """/clear and a kill right behind it: whether the agent did it before is for the files to say."""
    s.need(now['build'] == 'new'); was = s.cur; rig.say(s.id, '/clear'); time.sleep(float(gap)); rig.restart(); time.sleep(2); s.settle(); w, t = s.prompt(); rig.say(s.id, t); until(lambda: s.sent(w), 40); r = s.sent(w)
    heard = [x for role, y in r['turns'] for x in words(role, y)] if r else []
    if heard == ['ask-' + w]: s.fresh()
    else: print('  .. that /clear never came to the agent')
    s.came(w)
def handresume(s, err='0'):
    s.need(s.transport == 'pty' and now['build'] == 'new'); h, ws = hand(int(err)); ok = s.typed('/resume ' + h, 15)
    if not ok: fail(s, '/resume of a conversation by hand', 'the row names no new file: %s' % s.file(), 'chat'); return
    s.cur = Conv(h); s.cur.hand = ws; s.convs.append(s.cur); s.allhand |= {*ws, 'bad' + ws[0][3:]}; s.handerrs += int(err)
def resumeback(s, n):
    """/resume <id>, back to an earlier conversation of its own."""
    s.need(s.transport == 'pty' and now['build'] == 'new'); c = s.convs[int(n)] if int(n) < len(s.convs) else None
    if not c or c is s.cur or not c.id or not (c.since or c.hand): raise Skip
    if not s.typed('/resume ' + c.id, 15): fail(s, '/resume back', 'the row stays at %s' % s.file(), 'chat'); return
    s.cur = c
def rewind(s, back, kill=None):
    back = len(s.cur.since) if back == 'all' else int(back); assert back < 40; s.need(s.transport == 'pty' and now['build'] == 'new' and not s.cur.loose and len(s.cur.since) >= back)
    if any('ERR' in e.tokens or 'said-' + e.w not in e.tokens for e in s.cur.since[-back - 1:]) or now.get('noback') is s.cur: raise Skip
    L.rewind(type('X', (), dict(id=s.id, chat=[], mem=[])), back); gone = s.cur.since[-back:]; s.cur.since = s.cur.since[:-back]; s.cur.all = [e for e in s.cur.all if e not in gone]; gone = [e for e in gone if not any(e in c.all for c in s.convs)]; s.chat = [e for e in s.chat if e not in gone];   # one that another conversation has on its branch stays s.gone |= {x for e in gone for x in e.tokens}
    if kill is None: s.say(); return                                # the chat is right from the next message on
    if kill == 'before': rig.restart(); time.sleep(1); s.say(); return
    w, t = s.prompt(); rig.say(s.id, t); time.sleep(float(kill)); rig.kill(); time.sleep(2); rig.start(); time.sleep(1); s.settle(); s.came(w)
def undo(s):
    """The app's undo: the files go back, the conversation does not."""
    s.need(s.transport == 'stream' and now['build'] == 'new'); u = [i for i in rig.items(s.id) if i['kind'] == 'user_message' and i.get('uuid')]
    if not u: raise Skip
    rig.http('POST', '/sessions/%s/rewind-files' % s.id, {'user_message_id': R.choice(u)['uuid']}); s.settle()
def compact(s):
    s.need(bool(s.cur.since) and 'said-' + s.cur.since[-1].w in s.cur.since[-1].tokens and now['build'] == 'new'); rig.say(s.id, '/compact'); ok = until(lambda: rig.chat(s.id)[-1][0] == 'compaction', 12); time.sleep(.5); s.settle()
    s.cur.since, s.cur.hand, s.cur.loose = [], [], True
def branch(s):
    s.need(s.transport == 'pty' and now['build'] == 'new' and bool(s.cur.since)); usd = lambda: round((s.row().get('usage') or {}).get('cost_usd') or 0, 6); time.sleep(1); was = usd()
    if not s.typed('/branch'): raise Skip
    s.cur = s.cur.copy(s.file()); s.convs.append(s.cur); time.sleep(1)
    if usd() > was + 1e-6: fail(s, 'the cost at a /branch', '%s, before it %s' % (usd(), was), 'cost')
def fork(s, name, at=None):
    """A fork of it all, or at a message."""
    if s.aside or now['build'] != 'new' or not s.chat or s.unsure: raise Skip   # unsure: nobody knows yet whether the /clear before the kill came to be
    if s.alive: s.settle()
    p = {'sessionId': s.id}; k = len(s.chat)
    if at:
        k = int(at); e = s.chat[k] if 0 < k < len(s.chat) else None
        if not e or e.free or 'ask-' + e.w not in e.tokens: raise Skip
        i = next((i for i in rig.items(s.id) if i['kind'] == 'user_message' and 'ask-' + e.w in i['text']), None); p['atMessageId'] = i.get('uuid') or i.get('message_id')
    f = Sess(name, 'stream'); conv = e.conv if at else s.cur
    f.cur.hand, f.cur.loose = list(conv.hand), conv.loose
    if at and e not in conv.since: f.cur.loose = True
    for x in s.chat[:k]: y = Entry(x.w, x.conv, *x.tokens, old=x.old); y.opt = x.opt; y.free, y.overlap, y.copied = x.free, x.overlap, True; f.chat.append(y); own = x in conv.since and (not at or e in conv.since); y.conv = f.cur if own else x.conv; own and f.cur.since.append(y); x in conv.all and f.cur.all.append(y)
    f.allhand = {t for c in s.convs for t in c.hand} | s.allhand; f.handerrs = s.handerrs; f.forkof = s; f.oldclear = False; f.cleared = s.cleared; f.did = list(s.did); f.virgin = False
    try: f.id = rig.bus('launch.fork', p)['sessionId']
    except Refused as e2:
        sessions.remove(f)
        if 'nothing has been said' in str(e2) or s.forkof and 'no message with that id' in str(e2): print('  .. refused, and told so:', str(e2)[-90:], flush=True); raise Skip   # a fork of an unsaid fork (notes.md, N4)
        return fail(s, 'a fork', e2, 'fork')
    f.settle(); time.sleep(1); f.transport = f.row().get('transport') or 'stream'
def end(s):
    s.need(); rig.end(s.id); s.alive = False; time.sleep(.4); unsaid(s)
def unsaid(s):
    """Claude keeps no file of a session nothing was said in, so that cannot be resumed (notes.md, N2)."""
    if not s.chat: s.aside = 'unsaid'
def resume(s, *silent):
    if s.aside or s.alive: raise Skip
    s.alive = True
    if silent: rig.launch('claude', None, resume=s.id, transport=s.transport); s.settle(); time.sleep(1); return
    w, t = s.prompt(); rig.launch('claude', t, resume=s.id, transport=s.transport); s.came(w, wait=60)


def dead(*those):
    for s in those or sessions:
        for p in list(agents(s)) if s.id else []:
            try: os.kill(p, 9)
            except OSError: pass


def mixed_up():
    """An older version tells terminals apart by their folder, so after a /clear there a session's row
    can name another one's file. That is its fault, and no later version can know: put aside."""
    files = rig.files(); cleared = [s for s in sessions if s.oldclear and s.transport == 'pty' and not s.aside]
    if len(cleared) > 1: print('  .. two terminals of one folder cleared on the old version', flush=True); [setattr(s, 'aside', 'old') for s in cleared]
    for s in sessions:
        if s.aside or not s.id: continue
        path = os.path.basename(str((rig.rowdb(s.id) or {}).get('transcript_path')))[:-6]
        others = [t for t in files.get(path, []) + s.tokens() if t != 'ERR' and not any('-%s-' % n in t for n in [s.name, 'hand'] + [o.name for o in kin(s)])]
        if not others and path and not s.oldclear and s.cur.id and path not in {c.id for c in s.convs}: others = ['nothing said yet, ' + path[:8]]   # another one's new file
        if others: print('  .. the old version gave %s words of another: %s' % (s.name, others[:3]), flush=True); s.aside = 'old'; [setattr(o, 'aside', o.aside or 'old') for o in sessions if o.oldclear and o.transport == 'pty']


def everywhere():
    """Also for those put aside: each word that was not taken back and that Claude's files have is in some chat of the list, and
    in none twice."""
    st, rows = rig.http('GET', '/history'); rows = (rows if isinstance(rows, list) else rows.get('sessions', [])) + rig.http('GET', '/sessions')[1]
    chats = {x: [w for k, t in rig.chat(x) for w in words(k, str(t)) if w[:4] in ('ask-', 'said')] for x in {r.get('id') or r.get('session_id') for r in rows}}
    for x in chats: bad = sorted(set(re.findall(r'bad-[a-z]+-\d+x', str(rig.chat(x))))); bad and print('  .. failed ones in %s: %s' % (x[:8], bad), flush=True)
    shown = {w for ws in chats.values() for w in ws}; inf = {w for ws in rig.files().values() for w in ws}; n = 0
    for s in sessions:
        mine = [t for e in s.chat for t in e.tokens if t[:4] in ('ask-', 'said') and t in inf and t not in e.opt]; n += len(mine); none = [t for t in mine if t not in shown]
        if none: problems.append(('NOWHERE', 'end', s.name)); print('\nFAIL [NOWHERE] %s %s (aside: %s): in Claude\'s files, in no chat of the list: %s' % (s.name, s.transport, s.aside, none), flush=True)
    for x, ws in chats.items():
        two = sorted({w for w in ws if ws.count(w) > 1})
        if two: problems.append(('TWICE', 'end', x[:8])); print('\nFAIL [TWICE] in the chat %s: %s' % (x[:8], two), flush=True)
    print('  .. all chats: %d words looked for, %d chats' % (n, len(chats)), flush=True)


def kin(s):
    out = []
    while s.forkof: s = s.forkof; out.append(s)
    return out


def engine(op, args):
    was = [s for s in sessions if s.alive and s.id]
    if op == 'kill': [s.settle() for s in was]; rig.kill(); time.sleep(float(args[0]) if args else 0); rig.start(); time.sleep(1)
    elif op == 'restart': [s.settle() for s in was]; rig.restart(hard=False); time.sleep(1)
    elif op == 'killdead': [s.settle() for s in was]; rig.kill(); dead(); rig.start(); time.sleep(1.5)
    elif op in ('old', 'new'):
        b = args[0] if op == 'old' else 'new'
        if b == now['build']: raise Skip
        [s.settle() for s in was]; b == 'new' and mixed_up(); rig.kill() if 'kill' in args else rig.stop(); now['build'] = b; rig_module.BIN = NEWBIN if b == 'new' else '/home/user/rev/bin/' + b; rig.start(); time.sleep(2)
    else: raise SystemExit('no such step: ' + op)
    for s in sessions:
        if op == 'new' and s.id and not s.alive and not s.aside and s.row().get('mode') not in ('stopped', None): s.alive = True   # only the old version took it for ended
    for s in was:
        s.settle(15); s.did.append('-.' + '.'.join([op, *args]))
        if s.row().get('mode') in ('stopped', None): s.alive = False; unsaid(s)


OPS = dict(fails=fails, faildead=faildead, cut=cut, begin=begin, open=opened, turn=turn, tool=tool, fail=failed, sub=subagent, subkill=subkill, interrupt=interrupt, clear=clear, clear2=clear2, clearsay=clearsay, queue=queue, queuedead=queuedead, mid=mid, saykill=saykill, killin=killin,
           clearkill=clearkill, handresume=handresume, resumeback=resumeback, rewind=rewind, undo=undo, compact=compact, branch=branch, fork=fork, end=end, resume=resume)


def run(step):
    now['n'] += 1; now['step'] = step; began = time.time(); a = step.split('.'); print('%2d %s' % (now['n'], step), end='', flush=True)
    a = [x.replace(',', '.') for x in a]                            # a number's point is a comma in a step
    bad = len(problems)
    try:
        if a[0] in ('kill', 'restart', 'killdead', 'old', 'new'): engine(a[0], a[1:])
        else:
            s = next((s for s in sessions if s.name == a[0]), None)
            if a[1] in ('begin', 'open'): s = Sess(a[0], a[2])
            if not s: raise Skip
            s.did.append(step); OPS[a[1]](s, *a[2:])
    except Skip: print('   (does not apply)', flush=True); return
    except Refused as e: print(); fail(s if a[0] not in ('kill', 'old', 'new') else None, 'refused', e, 'undelivered')
    trace.append(step); print('   %.0f s' % (time.time() - began), flush=True)
    if now['build'] == 'new':
        for s in sessions:
            if not s.aside: s.look('after it')
            if not s.aside: s.look_kids('after it')
    log = open(rig.root + '/serve.log', errors='replace').read()
    if log.count('panicked') > now.get('panics', 0): now['panics'] = log.count('panicked'); fail(None, 'panicked', log[log.index('panicked') - 200:][:900], 'panic')


NAMES = iter(a + b for a in 'abcdefgh' for b in 'abcdefghijklmnopqrstuvwxyz')
g = lambda *of: str(R.choice(of)).replace('.', ',')


def pick():
    """The next step, as it is written; only ones that apply."""
    ok = [s for s in sessions if not s.aside]; live = [s for s in ok if s.alive]
    fine = lambda s: 'M3' not in avoid or not (s.virgin and s.transport == 'pty')
    if now['build'] != 'new':
        left = now['old_left'] = now.get('old_left', R.randint(2, 4)) - 1
        if left < 0 or not ok: now.pop('old_left'); return 'new' + R.choice(['', '.kill'])
        s = R.choice(ok); return s.name + '.' + (R.choice(['turn'] * 5 + ['end'] * 2 + ['clear'] * ('R3' not in avoid)) if s.alive else 'resume')
    if not ok or len(ok) < 2 or len(live) < CAP and len(sessions) < 6 and R.random() < .1:
        t = {'mixed': R.choice(['stream', 'pty']), 'stream': 'stream', 'pty': 'pty'}[how]; n = next(NAMES); return '%s.%s.%s' % (n, R.choice(['begin', 'begin', 'open']), t)
    if R.random() < .14 and not only: return R.choice(['kill.0', 'kill.0', 'kill.3', 'restart', 'killdead'])
    if oldv != 'none' and (R.random() < .12 or not now.get('went') and len(trace) > count * .35): now['went'] = 1; return 'old.%s%s' % (oldv, R.choice(['', '.kill']))
    s = R.choice(ok); pty = s.transport == 'pty'
    if not s.alive: return s.name + R.choice(['.resume', '.resume', '.resume', '.resume.silent'] + ['.fork.' + next(NAMES)] * (len(live) < CAP and bool(s.chat)))
    if s.cleared and len(s.chat) < 4 and R.random() < .5: return s.name + '.' + R.choice(['turn', 'fail', 'sub', 'tool'])   # something to go back to
    if s.virgin: return s.name + '.' + R.choice([x for x in ['turn', 'clear', 'clear', 'clear2'] + ['handresume.0', 'handresume.1'] * pty if fine(s) or x == 'turn'])
    many = [str(k) for k, c in enumerate(s.convs) if c is not s.cur and c.id and (c.since or c.hand)]; bad = [k for k in many if any('ERR' in e.tokens for e in s.convs[int(k)].since)]
    of = ['turn', 'turn', 'tool', 'fail', 'sub', 'sub', 'subkill.' + g(.5, 1.2, 2), 'interrupt.' + g(.5, 1.5), 'clear', 'clear', 'clear', 'clear2', 'clearsay.' + g(0, .3, 1), 'queue.1', 'queue.2', 'mid.' + g(.3, 1), 'saykill.' + g(0, .1, .4), 'killin.' + g(.3, 1, 2), 'clearkill.' + g(0, .2, .5), 'queuedead.' + g(0, .2, .7),
          'compact', 'end', 'end', 'end', 'fails.2', 'fails.3', 'faildead.1', 'faildead.2', 'cut.end', 'cut.agent', 'cut.both'] + ['rewind.1', 'rewind.1', 'rewind.1', 'rewind.2', 'rewind.2', 'rewind.all', 'rewind.1.before', 'rewind.1.' + g(.4, .8), 'rewind.2.' + g(.4, .8), 'branch', 'branch', 'branch', 'handresume.0', 'handresume.1'] * pty + ['undo'] * (not pty) + ['resumeback.' + k for k in (bad * 2 + many * 3)[:8]] * pty
    if len(live) < CAP and len(sessions) < 7:
        at = [k for k, e in enumerate(s.chat) if k and 'ask-' + e.w in e.tokens and not e.free]; n = None
        of += ['fork', 'fork'] + (['forkat.%s' % R.choice(at)] * 2 if at else [])
    gate = {'M5': lambda o: o[:3] in ('sub',) or o.startswith('subkill'), 'R6': lambda o: pty and o.split('.')[0] in ('queue', 'clearsay'), 'R5': lambda o: o.startswith('queuedead'), 'R9': lambda o: o == 'branch', 'R2': lambda o: o.startswith('resumeback') and o.split('.')[1] in bad}
    of = [o for o in of if not any(k in avoid and f(o) for k, f in gate.items())]; of = [o for o in of if not only or o.split('.')[0] in only] or ['turn']
    o = R.choice(of)
    if o == 'fork': o = 'fork.' + next(NAMES)
    elif o.startswith('forkat'): o = 'fork.%s.%s' % (next(NAMES), o.split('.')[1])
    return s.name + '.' + o


def finish():
    """An import of the agents' files into an empty chats.db says the same, and a delete leaves nothing."""
    now['n'] += 1; now['step'] = 'the end'
    if now['build'] != 'new': run('new')
    now['step'] = 'the end'
    for s in sessions:
        if s.alive and s.id:
            s.settle(); s.alive = False
            try: rig.end(s.id)
            except Refused as e:
                print('  .. %s has no agent any more, its row says %s' % (s.name, s.row().get('mode')), flush=True)
                if not ('no wrapper' in str(e) or '410 Gone' in str(e)) or not any(t.startswith('old') for t in trace): fail(s, 'the stop', e, 'row')
    time.sleep(.5); everywhere()
    mine = [s for s in sessions if not s.aside]
    for s in mine: s.look('once stopped') and s.look_kids('once stopped')
    if A.no_end: return
    now['step'] = 'import into an empty chats.db'; rig.stop(); rig.drop_chats(); rig.start(); time.sleep(.5)
    for s in [s for s in mine if not s.aside and not s.oldclear]:
        # In the order in which it was said; what a fork has from before is in its source's files.
        for e in s.chat: e.free = e.free or e.copied
        s.anyorder = 1                                              # nothing is lost by that: for a later PR
        s.look('imported from the files alone', 15) and (s.forkof or s.look_kids('imported from the files alone', 15))
    now['step'] = 'delete'; ids = [s for s in sessions if s.id]
    if not ids: return
    for s in ids[1:]: gone(s)
    if ids[1:] and not ids[0].aside and not ids[0].oldclear: ids[0].look('the others deleted')
    gone(ids[0]); st, rows = rig.http('GET', '/history'); rows = (rows if isinstance(rows, list) else rows.get('sessions', [])) + rig.http('GET', '/sessions')[1]; mine = {s.id for s in ids}
    for x in {r.get('id') or r.get('session_id') for r in rows} - mine:
        # An older version makes a session of its own of what a cleared terminal goes on with.
        said = [w for k, t in rig.chat(x) for w in words(k, str(t))]
        if now.get('went') or any(t.startswith('old') for t in trace): print('  .. a session more, %s, from the old version: %s' % (x[:8], said[:4]), flush=True); rig.bus('sessions.forget', {'sessionId': x})
        else: fail(None, 'a session too many', '%s %s' % (x, said), 'left')
    time.sleep(.5); rig.restart(); time.sleep(11.5)
    names = {s.name for s in ids}; word = re.compile(rb'(?:ask|said|bad|tool|kid)-(?:%s)-\d+x' % '|'.join(names).encode()); left = []
    for d, _, fs in os.walk(rig.root + '/data'):
        for f in fs:
            if 'shims/bin' in d: continue
            try: m = word.findall(open(d + '/' + f, 'rb').read())
            except OSError: continue
            if m: left.append((os.path.relpath(d + '/' + f, rig.root), sorted({x.decode() for x in m})[:5]))
    if left and any(t.startswith('old') for t in trace) and {f for f, _ in left} == {'data/state.db'} and not rows_with(names):
        print('  .. words in a free page of state.db, which the old version freed without blanking it:', left[0][1], flush=True); left = []
    if left: fail(None, 'a delete leaves words', left, 'left')
    for s in ids:
        if rig.items(s.id): fail(None, 'a deleted chat is there again', s.name, 'left')


def rows_with(names):
    """Rows of state.db that still have a word of these sessions."""
    c = sqlite3.connect('file:%s/data/state.db?mode=ro' % rig.root, uri=True); tables = [t for t, in c.execute("select name from sqlite_master where type='table'")]; word = re.compile('(?:ask|said|bad|tool|kid)-(?:%s)-' % '|'.join(names)); out = []
    for t in tables:
        try: out += [(t, str(r)[:200]) for r in c.execute('select * from "%s"' % t) if word.search(str(r))]
        except sqlite3.Error: pass
    c.close(); return out


def gone(s):
    try: rig.bus('sessions.forget', {'sessionId': s.id})
    except Refused as e: fail(s, 'the delete', e, 'delete')


began = time.time()
try:
    rig.start(); steps = None if not A.steps else (open(A.steps[1:]).read() if A.steps[0] == '@' else A.steps).split()
    if steps is not None: [run(x) for x in steps]
    else:
        tries = 0
        while len(trace) < count and tries < count * 3: tries += 1; run(pick())
    finish()
except SystemExit: raise
except Exception as e:
    import traceback; traceback.print_exc(file=sys.stdout); problems.append(('SCRIPT', now['step'], repr(e)[:200])); print('FAIL [SCRIPT] step %d %s: %r' % (now['n'], now['step'], e))
finally:
    rig.close(); print('steps: ' + ' '.join(trace)); tags = sorted({p[0] for p in problems})
    print('walk3 %d %s %s on %s, %d steps, %.0f s: %s' % (A.seed, how, oldv, os.path.basename(NEWBIN), len(trace), time.time() - began, 'all held' if not problems else '%d FAILED %s: %s' % (len(problems), tags, '; '.join(p[2] for p in problems)[:200])), flush=True)
sys.exit(bool(problems))
