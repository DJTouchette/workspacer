#!/usr/bin/env python3
"""Rows an older engine left (c27, d86), and what the next build makes of them,
judged only by "is it worse for the user than c27 to c27".
  rule.py make <flow> [d86]     the older build's part, kept as a snapshot, and
                                the control: the same rows with c27 again
  rule.py check <flow> [d86]    the same rows with COV_BIN / H_NEXT, and the verdict
  rule.py control <flow> [d86]  the control again, from the snapshot
  rule.py self <flow> [d86]     c27 against its own control: is the verdict steady?
  rule.py list
Flows where an agent stays open, or that begin with the newer build, have no
snapshot: `make` runs them c27 to c27, `check` with the newer build (live).
Stages: updated, start2, start3, resumed (each session, with what its Claude
knew), again, deleted (the first session goes, the others stay). See worse.py."""
from hlib import *
import tarfile, worse
STORE = os.environ.get('H_STORE', '/home/user/rev/logs/hidden/rule'); ROOTS_ = '/home/user/rev/roots/hidden-rule'
FLOWS, LIVE = {}, set()
def flow(*names, live=False):
    def put(f):
        for n in names: FLOWS[n] = f; live and LIVE.add(n)
        return f
    return put


class RRig(CRig):
    def start(self, *a, **k):
        if not self.fake or self.fake.poll() is not None:
            self.fake = subprocess.Popen(['python3', os.path.dirname(os.path.abspath(__file__)) + '/model_goes_on.py', str(self.model), self.log])
        return super().start(*a, **k)


class F:
    """What a flow works with: the rig and its sessions, each with all that was
    said in it (`chat`) and the words of conversations the user took it into (`also`, patterns)."""
    def __init__(s, name, older, fresh=True): s.name, s.older, s.ss, s.out, s.rig, s.hands = name, older, [], {'stages': {}, 'knew': {}}, None, []; rig_module.ROOTS = ROOTS_; s.rig = RRig('%s-%s' % (name, older), fresh=fresh); s.N = {}
    def add(s, x, label): x.label = label; x.also = []; s.ss.append(x); s.N[x.id] = label; time.sleep(2); return x
    def new(s, label, t='pty'): return s.add(S(s.rig, label.lower() * 2 if len(label) == 1 else label.lower(), t).begin(), label)
    def hand(s, n, hooks=True):
        hooks and not s.hands and global_hooks(s.rig); h = Hand(s.rig, '--session-id', str(uuid.uuid4())); h.n = n; s.hands.append(h); s.hand_say(h); return h
    def hand_say(s, h): h.ask(h.n); h.n += 1; time.sleep(1)
    def say(s, x):
        if not typed(x): raise RuntimeError('no answer in ' + x.label)
        time.sleep(1.5)
    def app(s, x, text=None):
        w, p = x.prompt(); s.rig.say(x.id, text or p)
        if not text: x.chat += ['ask-' + w, 'said-' + w]; until(lambda: any(r['answer'].get('text') == 'said-' + w for r in s.rig.requests()), 20)
        time.sleep(3)
    def cmd(s, x, c, say=True): keys(s.rig, x.id, c); time.sleep(4); say and s.say(x)
    def together(s, xs, h=None):
        ts = [threading.Thread(target=keys, args=(s.rig, x.id, '/clear')) for x in xs] + ([threading.Thread(target=h.type, args=('/clear',))] if h else []); [t.start() for t in ts]; [t.join() for t in ts]; time.sleep(4)
    def kill(s, x): s.rig.http('POST', '/sessions/%s/signal' % x.id, {'signal': 'SIGKILL'}); time.sleep(1.5)
    def end(s, x): s.rig.end(x.id); time.sleep(.3)
    def resume(s, x): s.rig.launch('claude', None, resume=x.id, transport='pty'); x.transport = 'pty'; time.sleep(5)
    def age(s, secs):
        """All the older build wrote so far is that much older. Only while it is down."""
        sql(s.rig, 'update events set timestamp=timestamp-%d' % secs, write=True); sql(s.rig, 'update sessions set last_event_at=last_event_at-%d, created_at=created_at-%d, ended_at=ended_at-%d' % (secs, secs, secs), write=True)
    def days_later(s): s.rig.stop(); s.age(300000); s.rig.start(); time.sleep(18)      # the hooks of ended sessions are trimmed by then
    def stage(s, name): s.out['stages'][name] = {x.label: {'chat': chat_words(s.rig, x.id), 'said': list(x.chat), 'also': x.also, 'listed': x.id in lists_of(s.rig)} for x in s.ss}; s.out.setdefault('everywhere', {})[name] = sorted({w for i in lists_of(s.rig) for w in chat_words(s.rig, i)})


def lists_of(rig): return lists(rig)['history']


# -- a terminal alone -----------------------------------------------------------
@flow('clear1', 'clear2', 'clear3', 'slow', 'empty')
def _(f):
    t = f.new('T')
    if f.name == 'slow':
        p = f.rig.home + '/.claude/settings.json'; d = json.load(open(p)); d['hooks'] = {e: [{'hooks': [{'type': 'command', 'command': 'sleep 12', 'timeout': 30}]}] for e in ('SessionStart', 'SessionEnd')}; json.dump(d, open(p, 'w')); f.kill(t); f.rig.launch('claude', None, resume=t.id, transport='pty'); time.sleep(22); keys(f.rig, t.id, '/clear'); time.sleep(32); f.say(t); d['hooks'] = {}; json.dump(d, open(p, 'w')); return
    for _ in range({'clear2': 2, 'clear3': 3}.get(f.name, 1)): f.cmd(t, '/clear')
    if f.name == 'empty': f.cmd(t, '/clear', False)
@flow('first')
def _(f):
    t = S(f.rig, 'tt', 'pty'); t.id = f.rig.launch('claude', None, transport='pty'); time.sleep(6); f.add(t, 'T'); f.cmd(t, '/clear')
@flow('branch', 'branchclear')
def _(f): t = f.new('T'); f.cmd(t, '/branch'); f.name == 'branchclear' and f.cmd(t, '/clear')
@flow('resumeown')
def _(f): t = f.new('T'); f.cmd(t, '/clear'); f.cmd(t, '/resume ' + t.id)
@flow('resumehand')
def _(f): h = f.hand(91, hooks=False); i = list(f.rig.files())[0]; h.quit(); t = f.new('T'); t.also = ['ask-hand-91x', 'said-hand-91x']; f.cmd(t, '/resume ' + i)
@flow('resumeother')
def _(f): o = f.new('O'); f.end(o); t = f.new('T'); t.also = o.also = ['*-oo-*', '*-tt-*']; f.cmd(t, '/resume ' + o.id)
@flow('clearresume')
def _(f): t = f.new('T'); f.cmd(t, '/clear'); f.kill(t); f.resume(t); f.say(t); f.cmd(t, '/clear')
@flow('reopened')
def _(f): t = f.new('T'); f.cmd(t, '/clear'); f.rig.restart(); time.sleep(3); f.say(t)         # hidden_row.py: a second session of the same words

# -- a folder shared with another terminal or a Claude begun by hand --------------
def shared(f, ours, who, when):
    other = None; cmd = {'clear': '/clear', 'branch': '/branch'}
    def mate(): return f.hand(1) if who == 'hand' else f.new('O')
    def theirs():
        if who == 'hand': other.type('/clear'); time.sleep(4); f.hand_say(other)
        else: f.cmd(other, '/clear')
    if ours == 'resumehand': h = f.hand(91, hooks=False); i = list(f.rig.files())[0]; h.quit(); f.hands.clear()
    if who != 'later': other = mate()
    if when == 'gone': other.type('/exit') if who == 'hand' else keys(f.rig, other.id, '/exit'); time.sleep(15)
    t = f.new('T')
    if who == 'later': other = mate()
    if when == 'before': theirs(); time.sleep(20)
    if ours == 'resumehand': t.also = ['ask-hand-91x', 'said-hand-91x']; f.cmd(t, '/resume ' + i)
    elif ours != 'none': f.cmd(t, cmd[ours], when != 'near'); when == 'near' and (theirs(), f.say(t))
    if when == 'after': time.sleep(20); theirs()
for c in ('clear-other-idle', 'branch-other-idle', 'clear-other-before', 'clear-other-after', 'clear-other-near', 'clear-other-gone', 'resumehand-other-idle', 'branch-other-after', 'clear-later-idle', 'branch-later-idle', 'resumehand-later-idle', 'clear-hand-idle', 'clear-hand-gone', 'clear-hand-before', 'clear-hand-after', 'branch-hand-gone', 'none-hand-after', 'none-other-after', 'none-later-before'): flow(c)(lambda f: shared(f, *f.name.split('-')))
flow('clear-other-idle-trim', 'none-other-after-trim', 'resumehand-other-idle-trim', 'clear-other-idle-kill')(lambda f: shared(f, *f.name.split('-')[:3]))
@flow('two')
def _(f): a = f.new('A'); b = f.new('B'); f.cmd(a, '/clear'); f.say(b)
def same(f, k, *o):
    xs = []; h = None
    for i in range(k):
        xs.append(f.new('ABC'[i]))
        if i == 0 and ('hand' in o or 'handclear' in o): h = f.hand(1)
    for _ in range(2 if 'twice' in o else 1): f.together([] if 'onlyhand' in o else xs[:1] if 'one' in o else xs, h if 'handclear' in o else None); [f.say(x) for x in xs]; h and f.hand_say(h)
for c in ('same-1-handclear-onlyhand', 'same-1-handclear', 'same-2', 'same-2-one', 'same-2-twice', 'same-2-hand', 'same-2-handclear', 'same-2-handclear-onlyhand', 'same-3', 'same-3-twice', 'same-3-handclear'): flow(c)(lambda f: same(f, int(f.name.split('-')[1]), *f.name.split('-')[2:]))
@flow('handfirst')
def _(f): f.new('T'); f.hand(1)

# -- who was in the folder is not easily seen ---------------------------------------
@flow('late', 'deleted', 'emptyb', 'olddays', 'olddeleted')
def _(f):
    """A is cleared, and B's row gets that."""
    a = f.new('A'); b = f.new('B'); f.cmd(a, '/clear', f.name != 'emptyb'); f.kill(a)
    if f.name == 'late': f.resume(a); f.say(a)
    if f.name.startswith('old'): f.kill(b); f.days_later()
    if 'deleted' in f.name: forget(f.rig, a.id); f.ss.remove(a)
@flow('fromapp', 'trimmed', 'plainends', 'wrongowner', 'wrongapp')
def _(f):
    n = f.name
    if n in ('fromapp', 'wrongapp'): r = f.new('R', 'stream'); f.end(r)
    if n in ('trimmed', 'wrongowner'): r = f.new('R'); f.end(r); f.days_later()
    a = f.new('A'); f.end(a)
    if n == 'plainends': r = f.new('R')
    else: f.resume(r)
    f.say(r); n.startswith('wrong') and f.new('B'); f.cmd(r, '/clear')
@flow('alone-longago', 'alone-deletedbefore', 'alone-deletedsince', 'alone-app', 'alone-appcleared', 'alone-handnohooks', 'alone-handnohooks-cleared')
def _(f):
    """Nobody else can have been in the folder, or it looks so. T is cleared."""
    n = f.name; h = None
    if 'app' in n: o = f.new('O', 'stream')
    elif 'hand' in n: h = f.hand(1, hooks=False)
    else: o = f.new('O'); f.kill(o)
    if n == 'alone-longago': f.days_later()
    if n == 'alone-deletedbefore': forget(f.rig, o.id); f.ss.remove(o)
    t = f.new('T')
    if n == 'alone-appcleared': f.app(o, '/clear'); f.app(o)
    if n.endswith('hooks-cleared'): h.type('/clear'); time.sleep(4); f.hand_say(h)
    f.cmd(t, '/clear')
    if n == 'alone-deletedsince': forget(f.rig, o.id); f.ss.remove(o)
@flow('notours-app')
def _(f):
    """With hooks for every Claude, a /clear in the app lands in the terminal's row."""
    global_hooks(f.rig); o = f.new('O', 'stream'); f.new('T'); f.app(o, '/clear'); f.app(o)
@flow('notours-appdeleted')
def _(f): global_hooks(f.rig); o = f.new('O', 'stream'); f.new('T'); f.app(o, '/clear'); f.app(o); f.kill(o); forget(f.rig, o.id); f.ss.remove(o)
@flow('owned')
def _(f):
    a = f.new('A'); b = f.new('B', 'stream'); ids = []
    for n, of in (('F', b), ('G', None)):
        of = of or ids[-1]; x = S(f.rig, n.lower() * 2, 'stream'); x.chat = list(of.chat); x.id = f.rig.bus('launch.fork', {'sessionId': of.id})['sessionId']; f.rig.settled(x.id); f.add(x, n); f.app(x); ids.append(x)
    f.end(b); d = f.new('D'); d.also = b.also = ['*-bb-*', '*-dd-*']; f.cmd(d, '/resume ' + b.id); e = f.new('E'); f.cmd(e, '/branch')

# -- an agent stays open, or the newer build comes first ------------------------------
@flow('live-open-clear', 'live-open-late', 'live-open-reopened', live=True)
def _(f, switch):
    a = f.new('A')
    if f.name != 'live-open-reopened': b = f.new('B')
    f.cmd(a, '/clear')
    if f.name == 'live-open-reopened': f.rig.restart(); time.sleep(3); f.say(a)
    if f.name == 'live-open-late': f.kill(a); f.resume(a); f.say(a)
    f.stage('older'); switch(True); f.stage('open'); [f.say(x) for x in f.ss]; time.sleep(3); f.stage('talked'); [f.kill(x) for x in f.ss]
@flow('live-back', 'live-backopen', 'live-backtwo', live=True)
def _(f, switch):
    """newer, older, newer"""
    opened = f.name == 'live-backopen'; f.rig.stop(); use(NEXT_); f.rig.start(); t = f.new('T'); f.name == 'live-backtwo' and f.new('B'); f.cmd(t, '/clear')
    for to in (f.older, NEXT_): opened or [f.kill(x) for x in f.ss]; switch(opened, to); opened or [f.resume(x) for x in f.ss]; f.say(t); to == f.older and f.cmd(t, '/clear'); time.sleep(2); to == NEXT_ and f.stage('back')
    [f.kill(x) for x in f.ss]
@flow('live-typed-earlier', 'live-typed-later', live=True)
def _(f, switch):
    """hand_resume.py: /resume into a hand-begun conversation that has a row, typed under the newer build"""
    def begin(): h = f.hand(1); i = [i for i, ws in f.rig.files().items() if any('hand' in w for w in ws)][0]; time.sleep(1); h.quit(); x = S(f.rig, 'hand', 'pty'); x.id = i; x.chat = ['ask-hand-01x', 'said-hand-01x']; return f.add(x, 'HAND')
    if f.name.endswith('later'): x = begin()
    t = f.new('T'); f.kill(t); f.rig.restart(hard=False)
    if f.name.endswith('earlier'): x = begin()
    switch(False); f.resume(t); t.also = ['*-hand-*']; x.also = ['*-tt-*']; f.cmd(t, '/resume ' + x.id); f.kill(t); f.ss.sort(key=lambda s: s.label != 'T')

# -- p9's conditions: alone in the folder, the end of the first one, whose words go ---------
@flow('ended-hand', 'ended-handexit', 'ended-hand-oldtrim')
def _(f):
    """T is opened and ended; then a Claude is begun by hand there, and the older build puts it under T."""
    t = f.new('T')
    if f.name == 'ended-handexit': keys(f.rig, t.id, '/exit'); time.sleep(4)
    else: f.end(t); time.sleep(1)
    h = f.hand(1); h.quit(); time.sleep(1)
    if f.name.endswith('oldtrim'): f.days_later()
@flow('ended-other', 'ended-otherdeleted', 'ended-appdeleted')
def _(f):
    """A is open, B is opened and ended, then A is cleared: that lands in B's row. Then A is deleted."""
    if 'app' in f.name: global_hooks(f.rig)
    a = f.new('A', 'stream' if 'app' in f.name else 'pty'); b = f.new('B'); f.end(b); time.sleep(1)
    if 'app' in f.name: f.app(a, '/clear'); f.app(a)
    else: f.cmd(a, '/clear')
    f.kill(a)
    if 'deleted' in f.name: forget(f.rig, a.id); f.ss.remove(a)
@flow('branch-reopened', 'clear2-reopened', 'branch-reopened-deleted', 'reopened-oldtrim')
def _(f):
    """The terminal's own conversation is a second session too; T's words in both."""
    t = f.new('T'); f.cmd(t, '/branch' if 'branch' in f.name else '/clear'); f.name.startswith('clear2') and f.cmd(t, '/clear'); f.rig.restart(); time.sleep(3); f.say(t); time.sleep(1); f.kill(t)
    if f.name.endswith('deleted'): [forget(f.rig, i) for i in rows(f.rig) if i != t.id]
    if f.name.endswith('oldtrim'): f.days_later()
@flow('clear1-oldtrim', 'clear1-crash')
def _(f):
    """Cleared alone; the hooks are gone by the update, or engine and agent died."""
    t = f.new('T'); f.cmd(t, '/clear')
    if f.name.endswith('crash'): f.rig.kill(); f.rig.close(); f.rig.start(); time.sleep(3)
    else: f.kill(t); f.days_later()
@flow('otherfolder')
def _(f):
    """A terminal in another folder whose transcripts are in the same one (dots and slashes are dashes there)."""
    d = f.rig.project + '-x'; os.makedirs(d); e = f.rig.project + '/x'; os.makedirs(e); c = json.load(open(f.rig.home + '/.claude.json')); c['projects'].update({d: {'hasTrustDialogAccepted': True}, e: {'hasTrustDialogAccepted': True}}); json.dump(c, open(f.rig.home + '/.claude.json', 'w'))
    f.add(S(f.rig, 'oo', 'pty', cwd=d).begin(), 'O'); t = f.add(S(f.rig, 'tt', 'pty', cwd=e).begin(), 'T'); f.cmd(t, '/clear')
@flow('live-open-alone', 'live-open-later', 'live-open-laterclear', 'live-open-branch', live=True)
def _(f, switch):
    """T goes on elsewhere under the older build; B, if any, has that in its row. Open through the update."""
    t = f.new('T')
    if f.name != 'live-open-alone': b = f.new('B')
    f.cmd(t, '/branch' if f.name.endswith('branch') else '/clear'); f.stage('older'); switch(True); f.stage('open')
    if f.name.endswith('laterclear'): f.cmd(b, '/clear')
    [f.say(x) for x in reversed(f.ss)]; time.sleep(3); f.stage('talked'); f.name != 'live-open-alone' and (f.cmd(b, '/clear'), f.stage('cleared')); [f.kill(x) for x in f.ss]
@flow('live-fork', live=True)
def _(f, switch):
    """A fork of a session whose row names another's transcript"""
    a = f.new('A'); b = f.new('B'); f.cmd(a, '/clear'); [f.kill(x) for x in (a, b)]; switch(False); import_all(f.rig); x = S(f.rig, 'ff', 'stream'); x.chat = list(b.chat); x.id = f.rig.bus('launch.fork', {'sessionId': b.id})['sessionId']; f.rig.settled(x.id); f.add(x, 'F'); f.app(x); f.stage('forked'); f.kill(x)

@flow('first-other', 'first-later')
def _(f):
    """A /clear is the first thing in T, so its first transcript was never written; another terminal is there."""
    f.name == 'first-other' and f.new('O'); t = S(f.rig, 'tt', 'pty'); t.id = f.rig.launch('claude', None, transport='pty'); time.sleep(6); f.add(t, 'T'); f.name == 'first-later' and f.new('O'); f.cmd(t, '/clear')
@flow('live-move', 'live-move-alone', live=True)
def _(f, switch):
    """A session whose row names another transcript moves to another account"""
    rig = f.rig; two = rig.home + '/.claude-two'; os.makedirs(two); shutil.copy(rig.home + '/.claude/settings.json', two); shutil.copy(rig.home + '/.claude.json', two + '/.claude.json')
    if f.name == 'live-move': a = f.new('A')
    b = f.new('B'); f.cmd(b if f.name.endswith('alone') else a, '/clear'); [f.kill(x) for x in f.ss]; switch(False); import_all(rig); rig.bus('profiles.add', {'name': 'two', 'configDir': two}); p = next(p['id'] for p in rig.bus('profiles.list', {}) if p['name'] == 'two')
    f.resume(b); print('moved', rig.bus('sessions.endAndResume', {'sessionId': b.id, 'profileId': p})); time.sleep(8); f.say(b); f.stage('moved'); f.kill(b)

# -- nothing of a terminal's own may go: T was cleared itself under the older build ---------
ACTS = ('first', 'second', 'sent', 'clear', 'back', 'branch', 'compact', 'sub', 'inway', 'killed', 'twice')
def stays(f, switch):
    """own-<who else>-<what T does after the update>. T says t1, /clear, t2, and is open through the update.
    who: alone | idle (O, begun before T) | quits (O ended 3 s before T's /clear: nothing proves
    that it was T) | before | after (O was cleared 20 s before T, or 12 s after)
    first, second: T speaks, before or after O | sent: by Workspacer, not typed | clear: again |
    back: /resume into its first conversation | branch | compact | sub: a subagent | inway: a prompt is sent
    the moment the older engine is killed | killed: the newer engine is killed at T's first hook |
    bg: a subagent of the first conversation is at work in the background all the time |
    twice: one more restart of the newer engine, with T open"""
    _, who, act = f.name.split('-'); rig = f.rig; o = None if who == 'alone' else f.new('O'); t = f.new('T')
    if who == 'before': f.cmd(o, '/clear'); time.sleep(20)
    if act == 'bg':
        w, x = t.prompt()
        for l in ('ask-' + w, 'CALL Agent {"description":"look","prompt":"SLOW 45\\nSAY child-words","subagent_type":"general-purpose","run_in_background":true}'): keys(rig, t.id, l + ' \\')
        keys(rig, t.id, 'SAY said-' + w); t.chat += ['ask-' + w, 'said-' + w]; say_(bool(until(lambda: any(q['answer'].get('text') == 'said-' + w for q in rig.requests()), 25)), 'a subagent in the background'); time.sleep(2)
    if who == 'quits': keys(rig, o.id, '/exit'); time.sleep(2.5); f.ss.remove(o); o = None
    f.cmd(t, '/clear')
    if who == 'after': time.sleep(12); f.cmd(o, '/clear')
    f.stage('older')
    if act == 'inway': w, x = t.prompt(); keys(rig, t.id, 'ask-%s \\' % w); rig.http('POST', '/sessions/%s/input' % t.id, {'text': 'SAY said-' + w, 'newline': False}); time.sleep(.5); rig.http('POST', '/sessions/%s/input' % t.id, {'text': '\r', 'newline': False}); time.sleep(.02); t.chat += ['ask-' + w, 'said-' + w]
    switch(True); f.stage('open')
    if act == 'second' and o: f.say(o)
    if act == 'sent':
        w, x = t.prompt(); r = rig.http('POST', '/sessions/%s/message' % t.id, {'text': x}); print('sent', r)
        if r[0] == 200: t.chat += ['ask-' + w, 'said-' + w]; until(lambda: any(q['answer'].get('text') == 'said-' + w for q in rig.requests()), 15); time.sleep(2)
        else: f.say(t)
    elif act in ('clear', 'back', 'branch'): f.cmd(t, {'clear': '/clear', 'back': '/resume ' + t.id, 'branch': '/branch'}[act])
    elif act == 'bg': time.sleep(50); f.stage('child ended'); f.say(t)
    elif act == 'compact': keys(rig, t.id, '/compact'); time.sleep(9); f.say(t)
    elif act == 'sub':
        w, x = t.prompt()
        for l in ('ask-' + w, 'CALL Agent {"description":"look","prompt":"SAY child-words","subagent_type":"general-purpose","run_in_background":false}'): keys(rig, t.id, l + ' \\')
        keys(rig, t.id, 'SAY said-' + w); t.chat += ['ask-' + w, 'said-' + w]; say_(bool(until(lambda: any(q['answer'].get('text') == 'said-' + w for q in rig.requests()), 25)), 'the subagent turn'); time.sleep(3)
    elif act == 'killed':
        n = len(sql(rig, 'select id from events')); w, x = t.prompt(); keys(rig, t.id, 'ask-%s \\' % w); rig.http('POST', '/sessions/%s/input' % t.id, {'text': 'SAY said-' + w, 'newline': False}); time.sleep(.5); rig.http('POST', '/sessions/%s/input' % t.id, {'text': '\r', 'newline': False}); t.chat += ['ask-' + w, 'said-' + w]; end = time.time() + 10
        while time.time() < end and len(sql(rig, 'select id from events')) == n: time.sleep(.001)
        rig.restart(); time.sleep(3); f.say(t)
    elif act == 'twice': f.say(t); rig.restart(); time.sleep(3); f.say(t)
    else: f.say(t)
    f.stage('acted'); f.say(t); o and f.say(o); f.say(t); time.sleep(3); f.stage('talked'); [f.kill(x) for x in f.ss]
for who in ('alone', 'idle'): [flow('own-%s-%s' % (who, a), live=True)(stays) for a in ACTS if (who, a) != ('alone', 'second')]
for who in ('alone', 'idle'): flow('own-%s-bg' % who, live=True)(stays)
[flow('own-quits-%s' % a, live=True)(stays) for a in ACTS + ('bg',) if a != 'second']
for who in ('before', 'after'): [flow('own-%s-%s' % (who, a), live=True)(stays) for a in ('first', 'second', 'clear', 'back')]
@flow(*['ownold-%s-%s' % (w, g) for w in ('alone', 'idle', 'quits') for g in ('back', 'forth', 'forthback')], live=True)
def _(f, switch):
    """T: t1, /clear, t2, /resume into its first, t3 (back), and /resume into the second again, t4 (forth), all
    under the older build; open through the update, t5, then into the other of the two, t6.
    forthback: after the update it goes to the first before it says anything"""
    _, who, go = f.name.split('-'); rig = f.rig; o = None if who == 'alone' else f.new('O'); t = f.new('T')
    if who == 'quits': keys(rig, o.id, '/exit'); time.sleep(2.5); f.ss.remove(o); o = None
    was = set(rig.files()); f.cmd(t, '/clear'); x = (set(rig.files()) - was).pop(); f.cmd(t, '/resume ' + t.id)
    if go != 'back': f.cmd(t, '/resume ' + x)
    f.stage('older'); switch(True); f.stage('open')
    if go != 'forthback': f.say(t); f.stage('acted')
    f.cmd(t, '/resume ' + (x if go == 'back' else t.id)); o and f.say(o); time.sleep(2); f.stage('talked'); [f.kill(i) for i in f.ss]
PRE = ('clear', 'branch', 'back', 'forth', 'clear2', 'atonce', 'reopened', 'bg')
def went(f, t, o, pre, x=None):
    """What T does in its own conversations, t1 said already."""
    rig = f.rig; was = set(rig.files()); new = lambda: (set(rig.files()) - was).pop()
    if pre == 'bg':
        w, _ = t.prompt()
        for l in ('ask-' + w, 'CALL Agent {"description":"look","prompt":"SLOW 30\\nSAY child-words","subagent_type":"general-purpose","run_in_background":true}'): keys(rig, t.id, l + ' \\')
        keys(rig, t.id, 'SAY said-' + w); t.chat += ['ask-' + w, 'said-' + w]; time.sleep(5)
    if pre == 'atonce': f.together([o, t]); f.say(t); f.say(o); return
    f.cmd(t, '/branch' if pre == 'branch' else '/clear')
    if pre in ('back', 'forth'): x = new(); f.cmd(t, '/resume ' + t.id)
    if pre == 'forth': f.cmd(t, '/resume ' + x)
    if pre == 'clear2': f.cmd(t, '/clear')
    if pre == 'sub':
        w, _ = t.prompt()
        for l in ('ask-' + w, 'CALL Agent {"description":"look","prompt":"SAY child-words","subagent_type":"general-purpose","run_in_background":false}'): keys(rig, t.id, l + ' \\')
        keys(rig, t.id, 'SAY said-' + w); t.chat += ['ask-' + w, 'said-' + w]; time.sleep(5)
    if pre == 'bg': time.sleep(28)       # the subagent of the first one ends: its hook comes late
@flow(*['kill-%s-%s' % (p, h) for p in PRE for h in ('typed0', 'typed1', 'sent0')], live=True)
def _(f, switch):
    """T goes its own ways under the older build, with O open beside it, and stays open. After the update it is
    told one thing; kill -9 at once (0) or after a second (1), a start, a kill, a start, and it talks on."""
    _, pre, how = f.name.split('-'); rig = f.rig; o = f.new('O'); t = f.new('T'); went(f, t, o, pre)
    if pre == 'reopened': rig.restart(); time.sleep(3); f.say(t)
    f.stage('older'); switch(True); f.stage('open'); n = len(sql(rig, 'select id from events')); w, x = t.prompt(); t.chat += ['ask-' + w, 'said-' + w]
    def type_(): keys(rig, t.id, 'ask-%s \\' % w); rig.http('POST', '/sessions/%s/input' % t.id, {'text': 'SAY said-' + w, 'newline': False}); time.sleep(.5); rig.http('POST', '/sessions/%s/input' % t.id, {'text': '\r', 'newline': False})
    if how.startswith('sent'):
        r = rig.http('POST', '/sessions/%s/message' % t.id, {'text': x}); print('sent', r)
        if r[0] != 200: type_()
    else: type_()
    end = time.time() + 10
    while time.time() < end and len(sql(rig, 'select id from events')) == n: time.sleep(.0005)
    time.sleep(int(how[-1])); rig.restart(); time.sleep(4); f.stage('killed'); rig.restart(); time.sleep(4); f.stage('killed again'); f.say(t); f.say(o); time.sleep(2); f.stage('talked'); [f.kill(i) for i in f.ss]
@flow(*['new-%s-%s' % (p, h) for p in ('clear', 'branch', 'back', 'forth', 'clear2', 'sub', 'bg', 'atonce') for h in ('alone', 'other') if (p, h) != ('atonce', 'alone')], live=True)
def _(f, switch):
    """The same ways under the newer build alone, kill -9 right after, twice."""
    _, pre, who = f.name.split('-'); rig = f.rig; rig.stop(); use(NEXT_); rig.start(); o = f.new('O') if who == 'other' else None; t = f.new('T'); went(f, t, o, pre); f.stage('before')
    for k in ('killed', 'killed again'): rig.restart(); time.sleep(4); f.stage(k)
    f.say(t); o and f.say(o); time.sleep(2); f.stage('talked'); [f.kill(i) for i in f.ss]
@flow('live-open-bkilled', 'live-open-btwice', 'live-open-bbothkilled', 'live-open-bfirst', 'live-open-bsent', 'live-open-bback', 'live-open-abfirst', live=True)
def _(f, switch):
    """The other way round: what A said after its /clear is in B's row, and B never left its own. It goes
    from B's chat with B's first word, whoever speaks first."""
    a = f.new('A'); b = f.new('B'); f.cmd(a, '/clear'); f.stage('older'); switch(True); f.stage('open')
    if f.name == 'live-open-abfirst': f.say(a)
    if f.name == 'live-open-bsent': w, x = b.prompt(); print('sent', f.rig.http('POST', '/sessions/%s/message' % b.id, {'text': x})); b.chat += ['ask-' + w, 'said-' + w]; time.sleep(6)
    elif 'killed' in f.name:
        if 'both' in f.name: f.say(a)
        rig = f.rig; n = len(sql(rig, 'select id from events')); w, x = b.prompt(); keys(rig, b.id, 'ask-%s \\' % w); rig.http('POST', '/sessions/%s/input' % b.id, {'text': 'SAY said-' + w, 'newline': False}); time.sleep(.5); rig.http('POST', '/sessions/%s/input' % b.id, {'text': '\r', 'newline': False}); b.chat += ['ask-' + w, 'said-' + w]; end = time.time() + 10
        while time.time() < end and len(sql(rig, 'select id from events')) == n: time.sleep(.0005)
        rig.restart(); time.sleep(4)
    elif f.name == 'live-open-btwice': f.rig.restart(); time.sleep(3); f.rig.restart(); time.sleep(3); f.say(b)
    elif f.name == 'live-open-bback': f.cmd(b, '/resume ' + b.id)
    else: f.say(b)
    f.stage('b spoke'); f.say(a); f.say(b); time.sleep(3); f.stage('talked'); [f.kill(x) for x in f.ss]


def after(f, build):
    """The newer build (or c27) starts on what there is."""
    rig = f.rig; use(build)
    for d in (.05, .1, .2, .3, .5) if f.name.endswith('-kill') else ():
        p = subprocess.Popen(rig.command('serve'), stdout=open(rig.root + '/serve.log', 'a'), stderr=subprocess.STDOUT, env=rig.env(), cwd=rig.root, start_new_session=True); time.sleep(d); p.kill(); p.wait()
    rig.start(); import_all(rig); time.sleep(1); f.stage('updated')
    for n in ('start2', 'start3'):
        rig.stop(); f.name.endswith('-trim') and f.age(200000); rig.start(); time.sleep(15 if f.name.endswith('-trim') else 1); import_all(rig); time.sleep(1); f.stage(n)
    for x in f.ss:
        w, p = x.prompt(); w = w[:-3] + '9' + w[-2:]; p = 'ask-%s\nSAY said-%s' % (w, w); x.chat += ['ask-' + w, 'said-' + w]
        # One begun in the app that is a terminal by now takes no message with its resume, c27 neither.
        typed_ = x.transport == 'pty' and f.name in ('fromapp', 'wrongapp') and x.label == 'R'
        try:
            rig.launch('claude', None if typed_ else p, resume=x.id, transport=x.transport, cwd=sql(rig, 'select cwd from sessions where id=?', x.id)[0]['cwd'] or rig.project)
            if typed_: time.sleep(7); keys(rig, x.id, 'ask-%s \\' % w); keys(rig, x.id, 'SAY said-' + w)
        except Refused as e: print('resume refused', x.label, str(e)[:200])
        got = lambda: [r for r in rig.requests() if r['answer'].get('text') == 'said-' + w]
        f.out['knew'][x.label] = [v for a, b in got()[-1]['turns'] for v in words(a, b) if v != 'ask-' + w] if until(got, 25) else None
        if f.out['knew'][x.label] is None: print('NO ANSWER', x.label, rig.row(x.id).get('mode'), rig.row(x.id).get('transcript_path'))
        time.sleep(2.5); f.kill(x)      # one after the other: two of them may be in one conversation
        if f.name.startswith('live-typed'): time.sleep(1); rig.restart()      # the hooks of every Claude made the other one live too; c27 refuses it then as well
    f.stage('resumed'); rig.restart(hard=False); import_all(rig); time.sleep(1); f.stage('again')
    if len(f.ss) > 1: gone = f.ss.pop(0); f.out['forget'] = forget(rig, gone.id)[0]; rig.restart(); import_all(rig); time.sleep(1); f.stage('deleted')
    f.out['panics'] = open(rig.root + '/serve.log', errors='replace').read().count('panicked at')


def snapshot(f, path):
    rig = f.rig; rig.close(); [h.quit() for h in f.hands]; f.age(120)       # a terminal that ended just now is still being read
    meta = dict(ports=[rig.model, rig.hook], at=time.time(), ss=[dict(id=x.id, label=x.label, name=x.name, n=x.n, chat=x.chat, also=x.also, transport=x.transport) for x in f.ss])
    json.dump(meta, open(rig.root + '/meta.json', 'w'))
    with tarfile.open(path, 'w:gz', compresslevel=1) as t: t.add(rig.root, arcname='.')


def restore(name, older, path):
    root = '%s/%s-%s' % (ROOTS_, name, older); shutil.rmtree(root, ignore_errors=True); os.makedirs(root)
    with tarfile.open(path) as t: t.extractall(root, filter='fully_trusted')
    meta = json.load(open(root + '/meta.json')); f = F(name, older, fresh=False)
    for p in (root + '/home/.claude/settings.json', root + '/home/.codex/config.toml'):
        s = open(p).read()
        for was, now in zip(meta['ports'], (f.rig.model, f.rig.hook)): s = s.replace(str(was), str(now))
        open(p, 'w').write(s)
    for m in meta['ss']: x = S(f.rig, m['name'], m['transport']); x.id, x.n, x.chat, x.also, x.label = m['id'], m['n'], m['chat'], m['also'], m['label']; f.ss.append(x); f.N[x.id] = x.label
    late = int(time.time() - meta['at']); late > 3600 and f.age(-late)      # else the hooks are trimmed, which is another flow
    return f


def run(name, older, build, snap=None):
    """(f, what came of it)"""
    if name in LIVE:
        global NEXT_
        NEXT_ = build; f = F(name, older)
        try:
            use(older); f.rig.start()
            def switch(opened, to=build): f.rig.kill() if opened else f.rig.stop(); use(to); f.rig.start(); time.sleep(3)
            FLOWS[name](f, switch); f.rig.stop(); f.age(120); after(f, build)
        finally: f.rig.close(); [h.quit() for h in f.hands]
    else:
        f = restore(name, older, snap)
        try: after(f, build)
        finally: f.rig.close()
    f.out['bad'] = list(FAILS); return f


if __name__ == '__main__':
    what = sys.argv[1]
    if what == 'list': print('\n'.join(FLOWS)); sys.exit()
    name, older = sys.argv[2], (sys.argv[3:] or ['c27'])[0]; os.makedirs(STORE, exist_ok=True); base = '%s/%s-%s' % (STORE, name, older); NEXT_ = NEXT
    if what in ('make', 'control'):
        if name not in LIVE and what == 'make':
            f = F(name, older)
            try: use(older); f.rig.start(); FLOWS[name](f); name_all(f.rig, f.N); show(f.rig, f.N, 'older'); print(events(f.rig, f.N)); [f.kill(x) for x in f.ss]; time.sleep(1); f.rig.stop(); snapshot(f, base + '.tgz')
            finally: f.rig.close(); [h.quit() for h in f.hands]
        f = run(name, older, 'c27', base + '.tgz'); json.dump(f.out, open(base + '.c27.json', 'w')); print('made', base)
    elif what == 'self': f = run(name, older, 'c27', base + '.tgz'); json.dump(f.out, open(base + '.self.json', 'w')); worse.one(base, 'self')
    else: f = run(name, older, NEXT, base + '.tgz'); json.dump(f.out, open('%s.%s.json' % (base, NEXT), 'w')); worse.one(base, NEXT)
    shutil.rmtree(f.rig.root, ignore_errors=True)
