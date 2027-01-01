#!/usr/bin/env python3
"""What a session cost: every answer once, whatever /clear, /resume back, stop,
fork, kill.   costs.py"""
from clib import *
rig = CRig('clara-costs-' + BUILD)


def spent(words): return sum((100 + r['n']) * 4e-6 + 20 * 2e-5 for r in rig.requests() if r['answer'].get('text') and r['answer']['text'] in words)
def snap(s):
    r = next((x for x in rig.bus('sessions.snapshots', {}) if x.get('sessionId', x.get('session_id')) == s.id), {}) if isinstance(rig.bus('sessions.snapshots', {}), list) else {}
    return (r.get('usage') or {}).get('cost_usd')
def right(s, when, also=()):
    want = spent(s.chat + list(also)); until(lambda: abs(s.cost()['usd'] - want) < 1e-6, 6); u = s.cost(); say_(abs(u['usd'] - want) < 1e-6, '%s %s: cost %s' % (s.name, s.transport, when), 'is %s, should be %.6f; status line %s' % (u, want, (rig.row(s.id).get('status_line') or {}).get('cost_usd')))


try:
    rig.start()
    for t in ('pty', 'stream'):
        s = S(rig, t[:1] + 'a', t).begin(); s.turn('TOOL echo hi'); tool = [] ; right_ = lambda when: right(s, when)
        s.turn(); s.fail(); first, m1 = s.file(), list(s.mem)
        base = s.cost()['usd'] - spent(s.chat); extra = base; print('tool call cost', round(extra, 6))
        ok = lambda when: (until(lambda: abs(s.cost()['usd'] - extra - spent(s.chat)) < 1e-6, 6), say_(abs(s.cost()['usd'] - extra - spent(s.chat)) < 1e-6, '%s: cost %s' % (t, when), [s.cost(), extra + spent(s.chat)]))
        s.clear(); ok('after /clear'); s.turn(); ok('a turn'); s.clear(); s.clear(); s.turn(); ok('two more'); rig.restart(); time.sleep(1); ok('killed'); s.end(); ok('stopped'); rig.restart(hard=False); ok('up'); s.resume(); ok('resumed'); s.clear(); s.turn(); ok('cleared')
        if t == 'pty':
            was = s.file(); rig.say(s.id, '/resume ' + first); until(lambda: s.file() != was, 10); time.sleep(2); s.mem = m1; s.turn(check=False); ok('/resume back'); s.end(); s.resume(check=False) if False else None; rig.restart(); ok('and stopped, up')
        else: s.end()
        r = [x for x in json.loads(json.dumps(rig.bus('sessions.snapshots', {}))) if s.id in json.dumps(x)] if isinstance(rig.bus('sessions.snapshots', {}), list) else rig.bus('sessions.snapshots', {}); print('snapshot', re.findall(r'"cost_?[uU][sS]?[dD]?": ?[0-9.]+', json.dumps(r))[:6], s.cost())
        s.resume() if t == 'stream' else (setattr(s, 'mem', [None]), s.resume()); ok('resumed again')
        f = S(rig, t[:1] + 'f', 'stream'); f.chat, f.mem = list(s.chat), list(s.mem); f.id = rig.bus('launch.fork', {'sessionId': s.id})['sessionId']; rig.settled(f.id); time.sleep(1); print('fork, nothing said', f.cost()); f.turn(check=False); time.sleep(1); print('fork, a turn', f.cost(), 'the original', s.cost()); f.clear(); f.turn(check=False); time.sleep(1); print('fork, cleared, a turn', f.cost()); print(rig.http('GET', '/usage')[0])
finally: done(rig)
