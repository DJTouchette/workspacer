#!/usr/bin/env python3
"""A random walk over two Claude sessions in one folder: turns, tool calls,
failed, interrupted and half-answered turns, /clear, /compact, stops, resumes,
kills of the engine at any moment. After each step: every word once and in
order, nothing that was there changed, the agent knows what was said since the
last /clear.   walk.py <seed> [steps] [stream|pty|mixed]"""
from clib import *
seed = int(sys.argv[1]); steps = int((sys.argv[2:] or ['28'])[0]); how = (sys.argv[3:] or ['mixed'])[0]; R = random.Random(seed)
rig = CRig('clara-walk%d-%s' % (seed, BUILD)); trace = []


class W(S):
    had = None
    def sig(self):
        return [(k, re.sub(r'\s+', ' ', str(t))[:60].strip()) for k, t in self.rig.chat(self.id) if k not in ('compaction',)]
    def same(self, when):
        """All that was there is there, in its place."""
        now = self.sig()
        if self.had is not None and now[:len(self.had)] != self.had:
            i = next((i for i, (a, b) in enumerate(zip(now, self.had)) if a != b), min(len(now), len(self.had)))
            say_(False, '%s %s: items changed %s' % (self.name, self.transport, when), 'at %d of %d: is %s, was %s' % (i, len(self.had), now[i:i + 4], self.had[i:i + 4]))
        c = {x: now.count(x) for x in now if 'rror' in x[1] or 'nterrupted' in x[1]}
        self.had = now; return c
    def interrupted(self):
        self.rig.settled(self.id, 20); w, text = self.prompt(['TOOL sleep 8']); self.rig.say(self.id, text); time.sleep(R.uniform(1.2, 3)); self.rig.bus('sessions.signal', {'sessionId': self.id, 'signal': 'SIGINT'})
        self.rig.settled(self.id, 20); time.sleep(1); self.chat.append('ask-' + w); self.mem.append('ask-' + w)
        if 'said-' + w in self.words(): self.chat.append('said-' + w); self.mem.append('said-' + w)


def living(s): return rig.row(s.id).get('mode') not in ('stopped', None)


def step(s):
    op = R.choice(['turn', 'turn', 'tool', 'fail', 'interrupt', 'clear', 'clear', 'clear-at-once', 'clear-kill', 'kill', 'kill-in-answer', 'restart', 'stop-resume', 'stop-kill-resume', 'compact', 'fail-kill', 'clear-stop-resume', 'kill-in-clear', 'queue'])
    trace.append((s.name, op)); print('  .. %s %s' % (s.name, op), flush=True)
    if not living(s): s.resume(); return
    if s.transport == 'pty' and op in ('queue', 'clear-at-once'): op = 'clear-stop-resume'   # a terminal drops that message (after_clear.py), before this change too
    if op == 'turn': s.turn()
    if op == 'tool': s.turn('TOOL echo hi-$RANDOM')
    if op == 'fail': s.fail()
    if op == 'interrupt': s.interrupted()
    if op == 'clear': s.clear()
    if op == 'clear-at-once': s.clear(wait=False); w, t = s.prompt(); rig.say(s.id, t); s.got(w, check=s.transport == 'stream')
    if op == 'queue':
        rig.settled(s.id); w, t = s.prompt(['SLOW 2']); rig.say(s.id, t); time.sleep(.5); rig.say(s.id, '/clear'); time.sleep(.3); v, u = s.prompt(); rig.say(s.id, u); s.got(w, check=False); s.mem = [None]; s.got(v); s.clears += 1; s.queued = True
    if op == 'clear-kill': s.clear(); time.sleep(R.random() * .6); rig.restart(); time.sleep(1)
    if op == 'kill-in-clear': s.clear(wait=False); time.sleep(R.random() * .6); rig.restart(); time.sleep(3); rig.settled(s.id); s.mem = [None]
    if op == 'kill': rig.restart(); time.sleep(1)
    if op == 'kill-in-answer': w, t = s.prompt(['TOOL sleep 1', 'SLOW 3']); rig.settled(s.id); rig.say(s.id, t); time.sleep(R.uniform(.7, 4)); rig.restart(); s.got(w)
    if op == 'restart': rig.restart(hard=False); time.sleep(1)
    if op == 'stop-resume': s.end(); s.right('stopped'); s.same('stopped'); s.resume()
    if op == 'clear-stop-resume': s.clear(); s.end(); s.resume()
    if op == 'stop-kill-resume': s.end(); rig.restart(); s.right('stopped, up'); s.same('stopped, up'); s.resume()
    if op == 'compact': s.turn(); rig.say(s.id, '/compact'); time.sleep(3); rig.settled(s.id); s.mem = [None]
    if op == 'fail-kill': s.fail(); rig.restart(); time.sleep(1.5)


try:
    rig.start(); kinds = {'mixed': ['pty', 'stream'], 'pty': ['pty'] * 2, 'stream': ['stream'] * 2}[how]
    ss = [W(rig, n, t).begin() for n, t in zip(('aa', 'bb'), kinds)]
    for n in range(steps):
        bad = len(FAILS); s = R.choice(ss); step(s)
        for x in ss: x.right('after step %d' % n); x.errors = x.errs(); x.same('after step %d' % n)
        if len(FAILS) > bad: print('     steps so far', trace[-4:], flush=True); [setattr(x, 'chat', x.words()) for x in ss]
    for s in ss: s.end() if living(s) else None; s.right('ended'); s.same('ended')
    for s in ss: print(s.cost())
    was = [s.sig() for s in ss]; rig.stop(); rig.drop_chats(); rig.start(); time.sleep(1)
    for s in ss: s.right('imported from the files alone')
finally: done(rig)
