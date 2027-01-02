"""claude|codex: delete while searches look at it, while it is resumed, after /clear, with a subagent; two restarts; it must not come back."""
from search_r2_life_lib import *
p = sys.argv[1]; rig = Rig('r2life-del-' + p); gone = {}; stop = threading.Event(); shown = []
def hammer():
    while not stop.is_set():
        for w, (id, at) in list(gone.items()):
            began = time.time(); h, inc = hits(rig, w)
            if h and began > at: shown.append((w, round(began - at, 2), h[0]['session_id'] == id, h[0].get('agent_id')))
        hits(rig, 'keeps'); time.sleep(.02)
def delete(w, id, via='bus'):
    r = rig.tried(lambda: rig.bus('sessions.forget', {'sessionId': id})) if via == 'bus' else rig.http('POST', '/sessions/%s/forget' % id)
    ok = 'REFUSED' not in str(r) and not (isinstance(r, tuple) and r[0] >= 300)
    if ok: gone[w] = (id, time.time())
    print('   delete', w, str(r)[:200], flush=True); return ok
def new(w, more=''):
    i = rig.launch(p, 'ask%s\n%sSAY %s ok' % (w, more, w)); rig.has(i, w + ' ok', 40); rig.settled(i); return i
try:
    rig.start(); keep = new('keeps'); ts = [threading.Thread(target=hammer) for _ in range(3)]; [t.start() for t in ts]
    a = new('delplain'); rig.end(a, 10); delete('delplain', a)
    b = new('deloutside'); rig.end(b, 10); time.sleep(5); f = file_of(rig, p, 'deloutside ok'); outside(rig, p, f, 'x\nSAY deloutside more'); delete('deloutside', b)
    if p == 'claude':
        c = new('delcleared'); rig.say(c, '/clear'); time.sleep(3); rig.settled(c); turn(rig, c, 'delcleared'); rig.end(c, 10); time.sleep(1); print('   both parts', len(hits(rig, 'delcleared', c)[0])); delete('delcleared', c)
        d = new('delsub', 'CALL Agent {"description":"d","prompt":"t\\nSAY delchild word","subagent_type":"general-purpose","run_in_background":false}\n'); time.sleep(6); print('   child found', [h.get('agent_id', '')[:8] for h in hits(rig, 'delchild', d)[0]]); rig.end(d, 10)
        if delete('delsub', d): gone['delchild'] = gone['delsub']
    # delete as it is resumed, both ways round
    for k, lag in enumerate((0, .05, .3, 1)):
        w = 'delresume' + 'abcd'[k]; e = new(w); rig.end(e, 10); other = Rig.__new__(Rig); other.__dict__ = dict(rig.__dict__, ws=None); err = []
        t = threading.Thread(target=lambda: err.append(other.tried(lambda: other.launch(p, 'again\nSAY %s resumed' % w, resumeSessionId=e)))); t.start(); time.sleep(lag); ok = delete(w, e); t.join()
        time.sleep(2); m = rig.row(e).get('mode'); print('   resumed at +%.2f: delete %s, resume %s, mode %s' % (lag, ok, str(err)[:80], m), flush=True)
        if m not in (None, 'stopped'): gone.pop(w, None); rig.settled(e); print('      runs: words', [h['snippet'][:30] for h in hits(rig, w, e)[0]], 'chat', len(rig.chat(e))); rig.end(e, 10); delete(w, e)
    time.sleep(3)
    for k in range(2): rig.kill() if k else rig.stop(); rig.start(); time.sleep(13 if k else 3)
    time.sleep(3); stop.set(); [t.join() for t in ts]
    for w in gone:
        h, inc = hits(rig, w)
        if h: bad('%s is back: %s' % (w, h[0]))
    print('   shown after a delete:', len(shown), shown[:6]); BAD.append('shown after delete') if shown else None
    print('   keeps', len(hits(rig, 'keeps', keep)[0]), 'history', len(rig.bus('sessions.history', {})['sessions']))
finally: stop.set(); over(rig)
