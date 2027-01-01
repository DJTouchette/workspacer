#!/usr/bin/env python3
"""Is a transcript given to the wrong session? An older build's rows, then the
next build three times, a resume of each, and a start. H_NEXT=c27 = control.
given.py <flow>
fromapp   R was begun in the app and ended; terminal A is ended, R is resumed as
          a terminal within seconds, cleared, and goes on
trimmed   the same with R a terminal whose hooks are days old and gone
wrongowner  like trimmed, but terminal B is started before R is cleared, and has
          the row: the words are R's, not A's
wrongapp  the same with R begun in the app
outside   the same with a conversation begun by hand, continued as a terminal
plainends A is ended, R (a fresh terminal) is started and cleared
late      A is cleared (its words go to B's row), ended, resumed and talks on
running   the same, A and B are open all through the update, then talk on
atonce    A and B are cleared in the same second and both talk on
deleted   A is cleared, B has its words, A is deleted
threeback two of H_NEXT, the older one (A cleared, resumed, talks), H_NEXT
empty     A is cleared, talks, is cleared again and nothing is said
emptyb    A is cleared and nothing is said, B (last started) has the row
handfirst a Claude begun by hand is put under T by its first hook, T says no more"""
from hlib import *
flow = sys.argv[1]; rig = CRig('given-%s-%s-%s' % (flow, OLDER, NEXT)); N = {}; ss = []; keep_open = flow == 'running'
def new(name, n, t='pty'): s = S(rig, n, t).begin(); N[s.id] = name; s.label = name; ss.append(s); time.sleep(2); return s
def resume(s): rig.launch('claude', None, resume=s.id, transport='pty'); s.transport = 'pty'; time.sleep(5)
def kill(s): rig.http('POST', '/sessions/%s/signal' % s.id, {'signal': 'SIGKILL'})
def look(when):
    every = {i: chat_words(rig, i) for i in rows(rig)}
    for s in ss:
        got = every.get(s.id, []); print('%-12s %-5s lost %s | foreign %s | twice %s | order %s' % (when, s.label, [w for w in s.chat if w not in got], [w for w in got if w not in s.chat], sorted({w for w in got if got.count(w) > 1}), 'ok' if [w for w in got if w in s.chat] == [w for w in s.chat if w in got] else got))
    print('%-12s nowhere %s | in two %s' % (when, [w for s in ss for w in s.chat if not any(w in v for v in every.values())], sorted({w for s in ss for w in s.chat if sum(w in v for v in every.values()) > 1})), flush=True)
def clear(s, say=True): keys(rig, s.id, '/clear'); time.sleep(4); say and typed(s); time.sleep(2)
def outside(): return [(N.get(c.get('id'), c.get('id')), str(c.get('title') or c.get('firstPrompt') or '')[:40]) for c in rig.bus('sessions.outside', {})['conversations']]
try:
    use(NEXT if flow == 'threeback' else OLDER); rig.start()
    if flow in ('fromapp', 'trimmed', 'outside', 'plainends', 'wrongowner', 'wrongapp'):
        if flow in ('fromapp', 'wrongapp'): r = new('R', 'rr', 'stream'); r.end()
        if flow in ('trimmed', 'wrongowner'):
            r = new('R', 'rr'); r.end(); time.sleep(1); rig.stop(); sql(rig, 'update events set timestamp=timestamp-200000', write=True); sql(rig, 'update sessions set last_event_at=last_event_at-200000, created_at=created_at-200000, ended_at=ended_at-200000', write=True); rig.start(); time.sleep(20); print('hooks left of R', [e[1] for e in events(rig, N)])
        if flow == 'outside': hid = str(uuid.uuid4()); N[hid] = 'HAND'; h = Hand(rig, '--session-id', hid); h.ask(91); time.sleep(1); h.quit()
        a = new('A', 'aa'); a.end(); t0 = time.time()
        if flow in ('fromapp', 'trimmed', 'wrongowner', 'wrongapp'): resume(r)
        elif flow == 'plainends': r = new('R', 'rr')
        else:
            r = S(rig, 'rr', 'pty'); r.label = 'R'; r.chat = ['ask-hand-91x', 'said-hand-91x']
            r.id = rig.bus('launch.continueOutside', {'provider': 'claude', 'id': hid, 'skipPermissions': True, 'transport': 'pty'})['sessionId']
            N[r.id] = 'R'; ss.append(r); time.sleep(6); print('transport', rig.row(r.id).get('transport'))
        typed(r); time.sleep(2); flow.startswith('wrong') and new('B', 'bb'); clear(r)
    if flow in ('late', 'running', 'deleted', 'emptyb', 'threeback'):
        a = new('A', 'aa'); b = new('B', 'bb')
        if flow == 'threeback': clear(a); rig.restart(hard=False) if False else None; rig.kill(); use(OLDER); rig.start(); time.sleep(3); [(kill(s), time.sleep(1)) for s in (a, b)]; time.sleep(2); resume(a); resume(b)
        clear(a, flow != 'emptyb')
        if flow in ('late', 'threeback'): a.end() if rig.row(a.id).get('mode') != 'stopped' else kill(a); time.sleep(2); resume(a); typed(a); time.sleep(2)
        if flow == 'deleted': kill(a); time.sleep(2)
    if flow == 'atonce':
        a = new('A', 'aa'); b = new('B', 'bb'); ts = [threading.Thread(target=keys, args=(rig, s.id, '/clear')) for s in (a, b)]; [x.start() for x in ts]; [x.join() for x in ts]; time.sleep(4); typed(a); typed(b); time.sleep(2)
    if flow == 'empty': a = new('A', 'aa'); clear(a); clear(a, False)
    if flow == 'handfirst': global_hooks(rig); t = new('T', 'tt'); h = Hand(rig, '--session-id', str(uuid.uuid4())); h.ask(1); time.sleep(2); h.quit()
    name_all(rig, N); show(rig, N, 'older'); print('hooks', events(rig, N)); look('older')
    if flow == 'deleted': print('delete A', forget(rig, a.id)); ss.remove(a)
    if keep_open: rig.kill()
    else: [kill(s) for s in ss]; time.sleep(32); rig.stop()
    use(NEXT); rig.start(); time.sleep(3 if keep_open else 0); import_all(rig); time.sleep(1); show(rig, N, 'updated'); look('updated'); print('outside', outside())
    if keep_open: [typed(s) for s in ss]; time.sleep(3); show(rig, N, 'talked on'); look('talked on'); [kill(s) for s in ss]; time.sleep(32)
    for k in ('2nd start', '3rd start'): rig.restart(hard=False); import_all(rig); time.sleep(1); look(k)
    for s in ss:
        w, x = s.prompt(); rig.launch('claude', x, resume=s.id, transport='pty'); rig.has(s.id, 'said-' + w, 40); s.chat += ['ask-' + w, 'said-' + w]; time.sleep(2); q = [q for q in rig.requests() if q['answer'].get('text') == 'said-' + w]; print('KNEW %s %s' % (s.label, [v for m, n in q[-1]['turns'] for v in words(m, n)] if q else None))
    look('resumed'); [s.end() for s in ss]; time.sleep(1); rig.restart(hard=False); import_all(rig); time.sleep(1); look('up again'); show(rig, N, 'at the end'); [print('SAID', s.label, s.chat) for s in ss]; panics(rig)
finally: done(rig)
