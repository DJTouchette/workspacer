#!/usr/bin/env python3
"""A copy of the data folder, or a backup made in the app, taken while messages are on their way; work goes on; then it
is put back. Is a message gone, twice in the chat or twice at the agent?   H_NEXT=e6 putback.py <what>-<agents>
what: both | state (only state.db is the old one) | chats (only chats.db) | app (chats.backup, the chats deleted, chats.importBackup) |
      new (a backup into an empty data folder, Claude's files there) | bare (the same without them)   agents: alive | dead"""
from keep import *
what, agents = sys.argv[1].split('-'); b = NEXT; f = F('putback-%s-%s' % (sys.argv[1], b), 'c27'); rig = f.rig; env_ = rig.env; rig.env = lambda: dict(env_(), WORKSPACER_AGENT_SHIM='detach'); use(b); told = {}; data = rig.root + '/data'; snap = rig.root + '/snap'
DBS = lambda d, n: glob.glob('%s/%s.db*' % (d, n))
def send(s, long=False, *more): w, x = s.prompt((['fence-%s%d' % (s.name, s.n + 1)] + LINES if long else []) + list(more)); told.setdefault(s.label, []).append(w); rig.say(s.id, x); return w
def open_(): return [(f.N.get(r['session_id']), re.findall(r'ask-\S+', r['text'])[:1], r['step'], r['stint'] and r['stint'][-3:]) for r in sql(rig, 'select * from unsent')] if sql(rig, "select 1 from sqlite_master where name='unsent'") else 'no table'
def count(when, ss):
    main = [r for r in rig.requests() if r['tools'] and not r['answer'].get('compaction')]; bad = 0
    for s in ss:
        it = item_list(rig, s.id); shown = {w: sum('ask-' + w in t for k, t, _ in it if 'user' in k) for w in told[s.label]}; mine = [r for r in main if any('ask-%s-01x' % s.name in t for c, t in r['turns'])]; last = mine[-1]['turns'] if mine else []; model = {w: sum(t.count('ask-' + w) for c, t in last if c == 'user') for w in told[s.label]}; file = {w: n for w in told[s.label] for n in [sum(x.count('ask-' + w) for x in rig.files().values())]}
        notes = [t[:60] for k, t, _ in it if 'not have got' in t or 'did not get' in t or 'stopped before' in t or 'missing' in t]; wrong = {w: (shown[w], model[w], file[w]) for w in shown if shown[w] != 1 or model[w] != 1 or file[w] != 1}; words_ = [w for k, t, _ in it for w in words(k, t) if w.startswith('ask')]; order = words_ == sorted(words_); bad += bool(wrong) or not order
        print('  %-4s %s %s %s: %d messages%s%s%s' % ('BAD' if wrong or not order else 'ok', when, s.label, rig.row(s.id).get('mode'), len(shown), ', (shown, at the model, in Claude\'s files) %s' % wrong if wrong else '', ', notes %s' % notes if notes else '', '' if order else ', ORDER %s' % words_), flush=True)
    return not bad
try:
    rig.start(); ss = [begin(f, 'tb', 'pty', False), begin(f, 'hb', 'stream', False), begin(f, 'ti', 'pty', False)]
    for s in ss: told[s.label] = [s.name + '-01x']; send(s)
    time.sleep(3)
    for s in ss[:2]: send(s, False, 'WAIT 9')
    time.sleep(2); send(ss[0], True); send(ss[0]); send(ss[1]); send(ss[2], True); folder = rig.root + '/backups'; os.makedirs(folder)
    if what in ('app', 'new', 'bare'):
        print('  on their way:', open_()); print('  backup', ask(rig, 'chats.backup', {'folder': folder}).get('error')); settle(rig, 30); print('  on their way after it:', open_())
    else: rig.kill(); shutil.copytree(data, snap); print('  on their way in the copy:', open_()); rig.start()
    time.sleep(25); count('before', ss)
    for s in ss: send(s)
    time.sleep(6); count('went on', ss)
    if agents == 'dead': [f.kill(s) for s in ss]; time.sleep(2)
    if what == 'app':
        for s in ss: f.kill(s); print('  delete', forget(rig, s.id)[0])
        time.sleep(1)
    else:
        rig.stop()
        for n in {'both': ('state', 'chats'), 'state': ('state',), 'chats': ('chats',)}.get(what, ('state', 'chats')):
            [os.remove(p) for p in DBS(data, n)]
            if what in ('both', 'state', 'chats'): [shutil.copy2(p, data) for p in DBS(snap, n)]
        if what == 'bare': [os.remove(p) for p in glob.glob(rig.home + '/.claude/projects/*/*.jsonl')]
        rig.start()
    if what in ('app', 'new', 'bare'):
        if what != 'app': import_all(rig); time.sleep(1); print('  listed before the import', {f.N.get(i, i[:6]) for i in lists_of(rig)})
        print('  importBackup', ask(rig, 'chats.importBackup', {'path': glob.glob(folder + '/*.db')[0]}).get('error')); settle(rig, 30)
    time.sleep(25); print('  open now', open_()); count('put back', ss); up(f); import_all(rig); time.sleep(3); count('a start, an import', ss); print('  outside', [f.N.get(c.get('id'), c.get('id', '')[:6]) for c in ask(rig, 'sessions.outside').get('conversations', [])])
    for s in ss:
        m = rig.row(s.id).get('mode')
        if m in ('stopped', None): w, x = s.prompt(); told[s.label].append(w); rig.launch('claude', x, resume=s.id, transport=s.transport)
        else: w = send(s)
        print('  next', s.label, 'was', m, answered(rig, w, 25))
    time.sleep(3); count('a message on', ss); [f.kill(s) for s in ss]; up(f); import_all(rig); time.sleep(2); ok = count('ended', ss); print('  open at last', open_()); panics(rig); say_(ok, '%s %s: every message once in the chat and at the agent' % (sys.argv[1], b))
except Exception as e: print('  broke', repr(e)[:400]); raise
finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
