#!/usr/bin/env python3
"""A terminal in a folder it shares, under an older build; then the next build,
started three times, and a resume. Judged by what the chats say, against the
same flow with H_NEXT=c27.
folder.py <ours> <who> <when> [trim] [kill]
ours: clear clear2 branch resumeown resumehand none (ours does nothing)
who:  other (a terminal begun before ours) | later (begun after it) | hand | none
when: idle | gone (quit long before) | quits (in the same second) | before after
      (cleared 20 s before or after ours) | near (cleared 4 s after ours)
trim: at the second start the hooks are days old; kill: starts are killed."""
from hlib import *
ours, who_, when = sys.argv[1:4]; opts = sys.argv[4:]; rig = CRig('folder-%s-%s-%s' % ('-'.join(sys.argv[1:]), OLDER, NEXT)); N = {}; stages = []
class H:
    """A Claude by hand with the same verbs as a terminal of ours."""
    def __init__(s): s.h = Hand(rig, '--session-id', str(uuid.uuid4())); s.n = 0; s.name = 'hand'; s.chat = []; s.ask()
    def ask(s): s.n += 1; s.h.ask(s.n); s.chat += ['ask-hand-%02dx' % s.n, 'said-hand-%02dx' % s.n]; time.sleep(1)
    def keys(s, c): s.h.type(c)
def mate():
    if who_ == 'hand': return H()
    o = S(rig, 'oo', 'pty').begin(); N[o.id] = 'OTHER'; o.ask = lambda: typed(o); o.keys = lambda c: keys(rig, o.id, c); return o
def stage(name):
    got = chat_words(rig, t.id); R = rows(rig); every = [w for i in R for w in chat_words(rig, i)]
    stages.append((name, [w for w in t.chat if w not in got], [w for w in got if w not in t.chat], sorted({w for w in got if got.count(w) > 1}), [w for w in t.chat + (o.chat if o and who_ != 'hand' else []) if w not in every], [w for w in chat_words(rig, o.id) if w not in o.chat] if o and who_ != 'hand' else []))
    order = [w for w in got if w in t.chat]; say_(order == [w for w in t.chat if w in got], '%s: in order' % name, order)
try:
    use(OLDER); rig.start(); o = None
    if who_ == 'hand': global_hooks(rig)
    if ours == 'resumehand': hid = str(uuid.uuid4()); N[hid] = 'HAND'; q = Hand(rig, '--session-id', hid); q.ask(91); time.sleep(1); q.quit()
    if who_ in ('other', 'hand'): o = mate(); time.sleep(1)
    if when == 'gone': o.keys('/exit'); time.sleep(20)
    t = S(rig, 'tt', 'pty').begin(); N[t.id] = 'T'; time.sleep(3)
    if who_ == 'later': o = mate(); time.sleep(1)
    def theirs(): o.keys('/clear'); time.sleep(4); o.ask()
    if when == 'before': theirs(); time.sleep(20)
    if when == 'quits': o.keys('/exit'); time.sleep(.3)
    def go(c): keys(rig, t.id, c); time.sleep(4); (when == 'near' and not near and (near.append(1), theirs())); typed(t); time.sleep(1)
    near = []
    for c in {'clear': ['/clear'], 'clear2': ['/clear'] * 2, 'branch': ['/branch'], 'resumeown': ['/clear', '/resume ' + t.id], 'resumehand': ['/resume ' + (hid if ours == 'resumehand' else '')], 'none': []}[ours]: go(c)
    if when == 'after': time.sleep(20); theirs()
    time.sleep(3); name_all(rig, N); show(rig, N, 'older'); print('hooks', [e for e in events(rig, N) if e[1] != 'UserPromptSubmit']); stage('older')
    if who_ == 'hand': o.h.quit()
    for s in [t] + ([o] if o and who_ != 'hand' else []): rig.http('POST', '/sessions/%s/signal' % s.id, {'signal': 'SIGKILL'})
    time.sleep(32); rig.stop(); use(NEXT)
    for d in (.05, .1, .15, .2, .3, .5) if 'kill' in opts else ():
        p = subprocess.Popen(rig.command('serve'), stdout=open(rig.root + '/serve.log', 'a'), stderr=subprocess.STDOUT, env=rig.env(), cwd=rig.root, start_new_session=True); time.sleep(d); p.kill(); p.wait()
    rig.start(); import_all(rig); time.sleep(1); show(rig, N, 'updated'); stage('updated')
    for k in ('2nd start', '3rd start'):
        rig.stop()
        if 'trim' in opts: sql(rig, 'update events set timestamp=timestamp-200000', write=True); sql(rig, 'update sessions set last_event_at=last_event_at-200000, created_at=created_at-200000, ended_at=ended_at-200000', write=True)
        rig.start(); time.sleep(15 if 'trim' in opts else 1); import_all(rig); time.sleep(1); stage(k)
    if 'trim' in opts: print('hooks left', len([e for e in events(rig, N) if e[1] != 'UserPromptSubmit']))
    w, x = t.prompt(); rig.launch('claude', x, resume=t.id, transport='pty'); print(rig.has(t.id, 'said-' + w, 40)); t.chat += ['ask-' + w, 'said-' + w]; time.sleep(2); stage('resumed')
    r = [r for r in rig.requests() if r['answer'].get('text') == 'said-' + w]; print('KNEW', [v for a, b in r[-1]['turns'] for v in words(a, b)] if r else None); t.end(); time.sleep(1); rig.restart(hard=False); import_all(rig); stage('up again'); show(rig, N, 'at the end')
    print('SAID', t.chat)
    for s in stages: print('%-10s lost %s | foreign %s | twice %s | nowhere %s | foreign in the other %s' % s)
    panics(rig)
finally: done(rig)
