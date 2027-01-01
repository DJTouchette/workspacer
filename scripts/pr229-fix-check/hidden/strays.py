#!/usr/bin/env python3
"""A Claude terminal that went on in other conversations under an older build;
then the next build starts, a second and a third time, and the terminal is
resumed. What does its chat have, and what does its Claude know?
strays.py <flow> ; run it with H_NEXT=c27 as the control.
flows: clear1 clear2 clear3 | slow (the user's own hooks take 12 s) | firstclear
| otherquits otherclears (a terminal begun earlier in the folder, just before or
after ours) | handquits handclears (a Claude begun by hand before it) |
resumeown resumehand resumeother | branch branchclear | clearresume (stopped and
resumed under the older one, and cleared again)   [trim: the hooks are a day old
at the second start]   [kill: the first start is killed]"""
from hlib import *
flow = sys.argv[1]; opts = sys.argv[2:]; rig = CRig('strays-%s-%s-%s' % ('-'.join(sys.argv[1:]), OLDER, NEXT)); N = {}; out = {}
def idle(): time.sleep(3)
def slowly(on):
    p = rig.home + '/.claude/settings.json'; d = json.load(open(p)); d['hooks'] = {e: [{'hooks': [{'type': 'command', 'command': 'sleep 12', 'timeout': 30}]}] for e in ('SessionStart', 'SessionEnd')} if on else {}; json.dump(d, open(p, 'w'))
def memory(w):
    r = [r for r in rig.requests() if r['answer'].get('text') == 'said-' + w]; return [x for a, b in r[-1]['turns'] for x in words(a, b)] if r else None
try:
    use(OLDER); rig.start(); h = o = None
    if flow.startswith('hand') or flow == 'resumehand':
        flow.startswith('hand') and global_hooks(rig); hid = str(uuid.uuid4()); h = Hand(rig, '--session-id', hid); N[hid] = 'HAND'; h.ask(1); time.sleep(1)
        if flow == 'resumehand': h.quit()
    if flow in ('otherquits', 'otherclears', 'resumeother'): o = S(rig, 'oo', 'pty').begin(); N[o.id] = 'OTHER'; o.turn()
    if flow == 'slow': slowly(True)
    t = S(rig, 'tt', 'pty'); first = flow != 'firstclear'
    if first: w, x = t.prompt(); t.id = rig.launch('claude', x, transport='pty'); t.chat += ['ask-' + w, 'said-' + w]; print(rig.has(t.id, 'said-' + w, 60))
    else: t.id = rig.launch('claude', None, transport='pty'); time.sleep(6)
    N[t.id] = 'T'; rig.settled(t.id, 30); idle(); t0 = time.time()
    def go(cmd, wait=4): keys(rig, t.id, cmd); time.sleep(wait if flow != 'slow' else 30)
    if flow in ('clear1', 'slow', 'firstclear'): go('/clear'); typed(t)
    if flow in ('clear2', 'clear3', 'resumeown'):
        for _ in range(3 if flow == 'clear3' else 1 if flow == 'resumeown' else 2): go('/clear'); typed(t)
    if flow == 'resumeown': go('/resume ' + t.id); typed(t)
    if flow == 'otherquits': keys(rig, o.id, '/exit'); go('/clear'); typed(t)
    if flow == 'otherclears': go('/clear'); keys(rig, o.id, '/clear'); time.sleep(4); typed(t)
    if flow == 'handquits': h.type('/exit'); time.sleep(.5); go('/clear'); typed(t)
    if flow == 'handclears': go('/clear', 1); h.type('/clear'); time.sleep(4); typed(t); h.ask(2)
    if flow == 'resumehand': go('/resume ' + hid); typed(t)
    if flow == 'resumeother': o.end(); go('/resume ' + o.id); typed(t)
    if flow.startswith('branch'): go('/branch', 6); typed(t)
    if flow == 'branchclear': go('/clear'); typed(t)
    if flow == 'clearresume': go('/clear'); typed(t); t.end(); time.sleep(1); rig.launch('claude', None, resume=t.id, transport='pty'); time.sleep(5); typed(t); go('/clear'); typed(t)
    idle(); name_all(rig, N); show(rig, N, 'older'); print('hooks', [e for e in events(rig, N) if e[1] != 'UserPromptSubmit'])
    if h: h.quit()
    for s in [x for x in (t, o) if x]: rig.http('POST', '/sessions/%s/signal' % s.id, {'signal': 'SIGKILL'})
    slowly(False) if flow == 'slow' else None; time.sleep(32); out['older'] = chat_words(rig, t.id); rig.stop(); use(NEXT)
    if 'kill' in opts:
        for d in (.05, .1, .2, .4):
            p = subprocess.Popen(rig.command('serve'), stdout=open(rig.root + '/serve.log', 'a'), stderr=subprocess.STDOUT, env=rig.env(), cwd=rig.root, start_new_session=True); time.sleep(d); p.kill(); p.wait()
    rig.start(); import_all(rig); time.sleep(1); out['updated'] = chat_words(rig, t.id); show(rig, N, 'updated')
    for k in ('second start', 'third start'):
        rig.stop()
        if 'trim' in opts: sql(rig, 'update events set timestamp=timestamp-200000', write=True); sql(rig, 'update sessions set last_event_at=last_event_at-200000, created_at=created_at-200000', write=True)
        rig.start(); time.sleep(2 if 'trim' not in opts else 15); import_all(rig); time.sleep(1); out[k] = chat_words(rig, t.id)
    if 'trim' in opts: print('hooks left', len(events(rig, N)))
    w, x = t.prompt(); rig.launch('claude', x, resume=t.id, transport='pty'); print(rig.has(t.id, 'said-' + w, 40)); rig.settled(t.id); time.sleep(1); t.chat += ['ask-' + w, 'said-' + w]; out['its Claude knew'] = memory(w); out['resumed'] = chat_words(rig, t.id)
    t.end(); time.sleep(1); rig.restart(hard=False); import_all(rig); out['stopped, up'] = chat_words(rig, t.id); name_all(rig, N); show(rig, N, 'at the end')
    print('SAID    ', t.chat); [print('%-16s %s' % (a, b)) for a, b in out.items()]; L = lists(rig)
    at = {i: chat_words(rig, i) for i in rows(rig)}; print('in no session ', [w for w in t.chat if not any(w in v for v in at.values())]); panics(rig)
    say_(len(out['stopped, up']) == len(set(out['stopped, up'])), 'nothing twice', out['stopped, up'])
finally: done(rig)
