#!/usr/bin/env python3
"""An engine restart in a turn, for the agents that are not Codex. A turn of
three calls and a slow answer; the engine is ended in it and comes back while the
turn goes on, or after it; then the chat is looked at running, stopped, after
another restart, resumed, and (Claude) against an import into an empty chats.db.
   turn.py <provider> [pty] [clean] [dead] [same] <where> ...
where: call1 call2 call3 (in that call), after1 after2 (between), answer, and two
or more of them for as many restarts in the one turn. clean: SIGTERM, not kill -9.
dead: the agent is killed too. same: a model that calls every call call_0.
calls=N: how many calls a turn has (3). gap=N: seconds without an engine (default 3). first: it is the session's first turn."""
import sys; sys.path.insert(0, '/home/user/rev/cov/scripts/chat-coverage')
import rig as rig_module
from rig import *
import re, glob
signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
provider, flags = sys.argv[1], sys.argv[2:]
WHERE = [f for f in flags if re.match('call\\d|after|answer', f)] or ['answer']
GAP = float(next((f[4:] for f in flags if f.startswith('gap=')), 3)); PTY = 'pty' in flags
FIXED = STANDIN and provider in ('copilot', 'opencode', 'pi'); bad = []
CALLS = range(1, 1 + int(next((f[6:] for f in flags if f.startswith('calls=')), 3)))
KEPT = '/home/user/rev/roots/others-oc-plugin'
SAID = ' '.join('w%d' % n for n in range(24))


class R(Rig):
    def settle_in(self, config):
        super().settle_in(config)
        if os.path.isdir(KEPT): shutil.copytree(KEPT, self.home + '/.config/opencode', dirs_exist_ok=True)
        if FIXED:
            for c in ('copilot', 'opencode', 'pi'): p = self.root + '/bin/' + c; s = open(p).read(); assert 'time.sleep(0.01)' in s; open(p, 'w').write(s.replace('time.sleep(0.01)', 'time.sleep(0.1)'))
    def model_up(self):
        if 'same' in flags and not self.fake:
            m = open(HERE + '/fake_model.py').read(); s = re.sub(r"'(call|toolu)_%08d' % \w+", r"'\1_0'", m); assert s != m
            open(self.root + '/same.py', 'w').write(s); self.fake = subprocess.Popen(['python3', self.root + '/same.py', str(self.model), self.log])
    def kill_agents(self):
        want = ('HOME=' + self.home).encode(); spare = {self.serve.pid if self.serve else 0, self.fake.pid}
        for pid in filter(str.isdigit, os.listdir('/proc')):
            try:
                if int(pid) not in spare and want in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0'): os.kill(int(pid), signal.SIGKILL)
            except OSError: pass


def check(ok, what, seen=''):
    print('%-4s %s%s' % ('ok' if ok else 'FAIL', what, '' if ok else ' | ' + str(seen)[:1500]), flush=True)
    if not ok: bad.append(what)


def tried(run):
    try: return run()
    except Exception as e: return 'REFUSED %r' % e


rig = R('turn'); more = {'transport': 'pty'} if PTY else {'instructions': 'Be brief.'} if 'rpc' in sys.argv else {}     # rpc: Pi without a terminal
squash = lambda t: ' '.join(str(t).split())


def prompt(n, slow): return 'question-%d-mango\n%sSLOW %d\nSAY %s end-%d' % (n, ''.join('TOOL sleep %s; echo $((%d+%d))-ran\n' % (2.5 if slow else 0, 1000 * n, c) for c in CALLS), 7 if slow else 0, SAID, n)


def words(i):
    """One word for what an item is."""
    k, t = i['kind'], squash(i.get('text') or i.get('content') or '')
    if k == 'user_message': return 'Q' + (re.search(r'question-(\d+)', t) or ['', '?' + t[:30]])[1]
    if k == 'tool_use': return 'use'
    if k == 'tool_result': return 'R' + (re.search(r'(\d{4})-ran|out-(\d+)', t) or [t[:40]])[0]
    if k == 'assistant_text':
        if FIXED:
            m = re.match(r't(\d+)-([ab])1 ', t + ' ')
            if m and t == ' '.join('t%s-%s%d' % (m[1], m[2], n) for n in range(1, 41)): return 'A%s%s' % (m[1], m[2])
            return 'text<%s..%s>' % (t[:12], t[-12:])
        m = re.fullmatch(re.escape(SAID) + r' end-(\d+)', t); return 'A' + m[1] if m else 'text<%s..%s>' % (t[:12], t[-12:])
    return k


def want(turns):
    out = []
    for n in turns:
        if FIXED: out += ['Q%d' % n, 'A%da' % n, 'use', 'Rout-%d' % n, 'A%db' % n] + (['text<over %d..over %d>' % (n, n)] if provider == 'copilot' else [])
        else: out += ['Q%d' % n] + sum((['use', 'R%d-ran' % (1000 * n + c)] for c in CALLS), []) + ['A%d' % n]
    return out


NOISE = ('reasoning', 'notice', 'system', 'turn_end', 'session_event', 'agent_event')
def see(id): return [w for w in map(words, rig.items(id)) if w not in NOISE]


def up_to(id, where):
    """Until the turn 2 is there."""
    end = time.time() + 60; FIRST = 1 if 'first' in flags else 2
    while time.time() < end:
        its = rig.items(id); ws = [words(i) for i in its]
        if 'Q%d' % FIRST in ws:
            ws = ws[ws.index('Q%d' % FIRST):]; text = ' '.join(squash(i.get('text') or '') for i in its[-3:]); uses, results = ws.count('use'), sum(w[0] == 'R' for w in ws)
            n = int(where[-1]) if where[-1].isdigit() else 0
            if where.startswith('call') and uses >= n and results == n - 1: time.sleep(0.5); return True
            if where.startswith('after') and results >= n: return True
            if where == 'answer' and ('t%d-b5 ' % FIRST in text if FIXED else its[-1]['kind'] == 'assistant_text' and re.search(r'w5\b', squash(its[-1]['text'])) and (results == len(CALLS))): return True
            # A terminal has no words before the end; the calls are over.
            if where == 'answer' and (PTY or provider == 'antigravity') and results == len(CALLS): time.sleep(3); return True
        time.sleep(0.03)
    check(False, 'the script saw ' + where, see(id)); return False


try:
    rig.model_up(); rig.start(); hold = rig.home + '/hold'; n = 1
    if 'first' in flags: turns = [1]
    else:
        id = rig.launch(provider, prompt(1, False), **more); rig.has(id, 't1-b40' if FIXED else 'end-1', 150); rig.settled(id); turns = [1, 2]
    if FIXED and WHERE[0].startswith('call'): open(hold, 'w').close()
    n = turns[-1]
    if 'first' in flags: id = rig.launch(provider, prompt(1, True), **more)
    else: rig.say(id, prompt(2, True))
    for w in WHERE:
        up_to(id, w)
        if 'clean' in flags: rig.stop()
        else: rig.kill()
        if 'dead' in flags: rig.kill_agents()
        if os.path.exists(hold): threading_gap = GAP; time.sleep(GAP / 2); os.remove(hold); time.sleep(GAP / 2)
        else: time.sleep(GAP)
        rig.start()
    last = 't%d-b40' % n if FIXED else 'end-%d' % n
    if 'dead' not in flags: rig.has(id, last, 60)
    rig.settled(id); time.sleep(1.5); got = {}
    def look(what, turns):
        got[what] = s = see(id)
        if 'dead' in flags or 'clean' in flags:
            # What there is of the cut turn: nothing twice, nothing out of order.
            full = want(turns); cut = [x for x in s if x != 'use' and not x.startswith('text<') and not (x[0] == 'R' and '-ran' not in x and 'out-' not in x)]; at = [full.index(x) for x in cut if x in full]
            check(at == sorted(set(at)) and all(x in full for x in cut) and all(x in s for x in want([t for t in turns if t != n]) ), what, s)
        else: check(s == want(turns), what, s)
    look('running', turns)
    def last_reply(): r = rig.mcp_call('get_conversation', {'sessionId': id, 'lastMessage': True})[1]; w = ('over' if provider == 'copilot' else 't%d-b1 ' % n) if FIXED else SAID; return w in r, r[:400]
    if not {'dead', 'clean'} & set(flags): check(*(lambda r: (r[0], 'last reply', r[1]))(last_reply()))
    tried(lambda: rig.end(id)); time.sleep(1); look('stopped', turns); rig.restart(); time.sleep(0.5); look('stopped, engine new', turns)
    for m in (n + 1,):
        r = tried(lambda: rig.launch(provider, prompt(m, False), resume=id, **more)); ok = rig.has(id, ('t%d-b40' % m) if FIXED else 'end-%d' % m, 90)
        if not ok: print('   resume said', r)
        rig.settled(id); time.sleep(1); turns = turns + [m]; look('resumed', turns)
    tried(lambda: rig.end(id)); time.sleep(1); look('stopped again', turns)
    if provider == 'claude':
        was = got['stopped again']; rig.stop(); [os.remove(p) for p in glob.glob(rig.root + '/data/chats.db*')]; rig.start(); time.sleep(0.5); fresh = see(id)
        check(was == fresh, 'as an import into an empty chats.db', 'saved %s\n      fresh %s' % (was, fresh))
finally:
    rig.close(); log = open(rig.root + '/serve.log').read(); check('panicked' not in log, 'no panic', log[-500:])
    if provider == 'opencode' and not STANDIN and not os.path.isdir(KEPT) and os.path.exists(rig.home + '/.config/opencode/package-lock.json'): shutil.copytree(rig.home + '/.config/opencode', KEPT, ignore=shutil.ignore_patterns('opencode.json*'))
    if sys.exc_info()[0]: bad.append('ended by %r' % (sys.exc_info()[1],))
    print('== %s: %s' % (' '.join(sys.argv[1:]), 'all held' if not bad else '%d FAILED %s' % (len(bad), bad)))
