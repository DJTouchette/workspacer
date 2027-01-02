#!/usr/bin/env python3
"""How long chats are kept (chats.setRetention), with messages on their way, live agents, forks, missing files.
H_NEXT=e5|m2 keep.py <case>
  who        every kind of session 99 days old, then 30 days: who goes, who stays
  trim       tool output of 30 days: what goes, and an import, a resume, a rewind, a fork, H_BACK and back, an empty chats.db
  doubt      a stored state of an older engine (none-other-after, clear-other-idle) 99 days old
  many-<how> 150 chats due: whole | kill | change | nofolder | gone | ro | full | killfolder | importing
  back       expired with a backup, and brought back by its import, then gone on with"""
from marks import *
import signal as sg
DAY = 86400; b = NEXT
def ask(rig, m, p=None):
    try: return rig.bus(m, p or {})
    except Exception as e: return {'error': str(e)[:300]}
def chats(rig, q, *a, write=False): return sql(rig, q, *a, db='chats', write=write)
def older(rig, ids, days):
    """All of these sessions happened so many days earlier: rows, hooks, chats, Claude's files. Only while the engine is down."""
    d = int(days * DAY); marks = ','.join("'%s'" % i for i in ids); sql(rig, 'update sessions set last_event_at=last_event_at-%d, created_at=created_at-%d, ended_at=ended_at-%d where id in (%s)' % (d, d, d, marks), write=True); sql(rig, 'update events set timestamp=timestamp-%d where session_id in (%s)' % (d, marks), write=True)
    if os.path.exists(rig.root + '/data/chats.db'): chats(rig, 'update chats set created_at=created_at-%d, updated_at=updated_at-%d where session_id in (%s)' % (d * 1000, d * 1000, marks), write=True)
    def shift(m): return time.strftime('%Y-%m-%dT%H:%M:%S', time.gmtime(calendar.timegm(time.strptime(m[1], '%Y-%m-%dT%H:%M:%S')) - d)) + m[2]
    for r in sql(rig, 'select transcript_path p, %s e from sessions where id in (%s)' % ('earlier_transcripts' if 'earlier_transcripts' in {x['name'] for x in sql(rig, 'pragma table_info(sessions)')} else 'NULL', marks)):
        for p in {r['p'], *json.loads(r['e'] or '[]')}:
            if p and os.path.isfile(p) and p.endswith('.jsonl') and p not in done_:
                done_.add(p); s = open(p).read(); s = re.sub(r'(?<="timestamp":")(\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d)(\.\d+Z)', shift, s); at = os.path.getmtime(p) - d; open(p, 'w').write(s); os.utime(p, (at, at))
import calendar; done_ = set()
def tool(s, n=300, long=0):
    """A command with a lot of output, and maybe a long input."""
    rig = s.rig; rig.settled(s.id, 20); w, _ = s.prompt(); c = 'for i in $(seq 1 %d); do echo out-%s-$i; done' % (n, w) + (' #' + 'y' * long if long else ''); t = '\n'.join(['ask-' + w, 'CALL Bash ' + json.dumps({'command': c, 'description': 'x'}), 'SAY said-' + w]); put(s, w, t); rig.say(s.id, t); say_(answered(rig, w, 30), '%s %s with a tool' % (s.name, w)); time.sleep(2); rig.settled(s.id, 20)
def keep(rig, days, tools=0, folder='', wait=90):
    """As the app does: a preview, then the change with what it said. Returns when nothing goes on."""
    p = {'keepDays': days, 'toolOutputDays': tools, 'backupFolder': folder}; was = until(lambda: (lambda x: None if 'still being imported' in x.get('error', '') else x)(ask(rig, 'chats.retentionPreview', p)), 60, .5) or {}; r = ask(rig, 'chats.setRetention', dict(p, chats=was.get('chats', 0), toolOutputs=was.get('toolOutputs', 0))); print('  set %s: preview %s -> %s' % (p, was, {k: r.get(k) for k in ('error', 'unconfirmed', 'held', 'going') if r.get(k)})); return settle(rig, wait) if wait else r
def settle(rig, wait=90):
    end = time.time() + wait; time.sleep(1); still = 0
    while time.time() < end and still < 3: still = 0 if ask(rig, 'chats.retention').get('going') else still + 1; time.sleep(.5)
    r = ask(rig, 'chats.retention'); print('  ' + re.sub(r'/home\S*/', '', str(r))[:600]); return r
def saved(rig): return {r['session_id'] for r in chats(rig, 'select distinct session_id from chats')}
def rows_(rig): return {r['id'] for r in sql(rig, 'select id from sessions')}
def listing(f, when, ss):
    rig = f.rig; h = set(lists_of(rig)); c = saved(rig); r = rows_(rig); got = {s.label: ('kept' if s.id in h and s.id in c else 'gone' if s.id not in h and s.id not in c and s.id not in r else 'PART: history %s, chats.db %s, row %s' % (s.id in h, s.id in c, s.id in r)) for s in ss}; print('  %s: %s' % (when, got), flush=True); return got
def texts(rig, id, tools=False): return [(k, t) for k, t, _ in item_list(rig, id) if tools or k.split('_')[0] in ('user', 'assistant')]
def right(f, when, ss):
    """Each chat has its words, once, in order, and as Claude's own files say."""
    ok = True
    for s in ss:
        ws = [w for k, t in texts(f.rig, s.id) for w in words(k, t)]; good = ws == s.chat; ok &= good
        if not good: print('  BAD  %s %s: has %s, should %s' % (when, s.label, ws, s.chat))
    say_(ok, '%s: %d chats whole, once, in order' % (when, len(ss))); return ok
case = sys.argv[1] if len(sys.argv) > 1 else ''
if __name__ == '__main__':
  if not case.startswith('many') and case != 'doubt': f = F('keep-%s-%s' % (case, b), 'c27'); rig = f.rig; env_ = rig.env; rig.env = lambda: dict(env_(), WORKSPACER_AGENT_SHIM='detach'); use(b)
  if case == 'who':
    try:
        rig.start(); N = ['old', 'oldh', 'parent', 'live', 'busy', 'open', 'typed', 'sent', 'nofile', 'unread', 'new']; S_ = {}
        for n in N: s = S_[n] = begin(f, n, 'stream' if n in ('oldh', 'sent') else 'pty', False); say(s, False)
        k = S(rig, 'child', 'stream'); k.sent = {}; k.chat = list(S_['parent'].chat); k.id = rig.bus('launch.fork', {'sessionId': S_['parent'].id})['sessionId']; rig.settled(k.id); f.add(k, 'child'); say(k, False); S_['child'] = k
        for n in N:
            if n not in ('live', 'busy', 'sent', 'typed'): f.kill(S_[n])
        f.kill(k); time.sleep(2)
        w, t = S_['busy'].prompt(['WAIT 75']); put(S_['busy'], w, t); rig.say(S_['busy'].id, t); time.sleep(1.5); w2, t2 = S_['busy'].prompt(); put(S_['busy'], w2, t2); rig.say(S_['busy'].id, t2); time.sleep(1)
        # killed right behind a send, and the agents with it
        lost = {}
        for n in ('sent', 'typed'): w, t = S_[n].prompt(); lost[n] = w; rig.say(S_[n].id, t)
        rig.kill()
        for p in filter(str.isdigit, os.listdir('/proc')):
            try:
                a = open('/proc/%s/cmdline' % p, 'rb').read().decode(errors='replace')
                if any(S_[n].id in a for n in ('sent', 'typed')) and int(p) != os.getpid(): os.kill(int(p), 9)
            except (OSError, ProcessLookupError): pass
        time.sleep(1); print('  open messages:', [(f.N.get(r['session_id']), r['text'][:12], r['step']) for r in sql(rig, 'select * from unsent')] if sql(rig, "select 1 from sqlite_master where name='unsent'") else 'no such table')
        if sql(rig, "select 1 from sqlite_master where name='unsent'"): sql(rig, "insert into unsent (session_id, id, sent_at, text, step, stint) values (?, 'made-up', ?, 'ask-open-77x open', 0, '')", S_['open'].id, int((time.time() - 99 * DAY) * 1000), write=True)
        files = {n: next(p for p in glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % S_[n].id)) for n in ('nofile', 'unread')}
        older(rig, [S_[n].id for n in N if n != 'new'], 99); os.remove(files['nofile']); os.remove(files['unread']); os.mkdir(files['unread'])
        rig.start(); time.sleep(6); print('  modes', {n: rig.row(S_[n].id).get('mode') for n in N}); print('  open messages now:', [(f.N.get(r['session_id']), r['text'][:12], r['step']) for r in sql(rig, 'select * from unsent')] if sql(rig, "select 1 from sqlite_master where name='unsent'") else '-'); import_all(rig); keep(rig, 30); got = listing(f, 'after 30 days', f.ss)
        want = {'old': 'gone', 'oldh': 'gone', 'parent': 'gone', 'live': 'kept', 'busy': 'kept', 'new': 'kept', 'child': 'kept', 'nofile': 'gone'}; say_(all(got[n] == v for n, v in want.items()), 'who goes', {n: got[n] for n in want if got[n] != want[n]}); print('  not asked of it: ', {n: got[n] for n in got if n not in want})
        for n in ('sent', 'typed', 'open', 'unread'):
            if got[n] == 'kept': print('  ', n, [(k, t[:60]) for k, t in texts(rig, S_[n].id)][-4:])
        time.sleep(1); until(lambda: answered(rig, w2, 1), 80); time.sleep(3); alive = [S_[n] for n in got if got[n] == 'kept' and n not in ('sent', 'typed', 'open', 'unread')]; right(f, 'who stays', alive); say(S_['live'], False); up(f); settle(rig); listing(f, 'a start', f.ss); right(f, 'a start', alive); [f.kill(S_[n]) for n in ('live', 'busy')]; up(f); import_all(rig); right(f, 'ended', alive); panics(rig)
    finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
  if case == 'trim':
    try:
        rig.start(); S_ = {}
        for n, how in (('tp', 'pty'), ('th', 'stream'), ('tn', 'stream'), ('tf', 'pty')): s = S_[n] = begin(f, n, how); tool(s, 300, 3000); say(s); tool(s, 50)
        ss = list(S_.values()); [f.kill(s) for s in ss]; time.sleep(2); rig.stop(); older(rig, [S_[n].id for n in ('tp', 'th', 'tf')], 99); rig.start(); import_all(rig); time.sleep(1); before = {s.label: texts(rig, s.id, True) for s in ss}; right(f, 'older', ss); up(f); size = os.path.getsize(rig.root + '/data/chats.db'); keep(rig, 0, 30); after = {s.label: texts(rig, s.id, True) for s in ss}
        for s in ss:
            x, y = before[s.label], after[s.label]; cut = [(k, len(t), len(u)) for (k, t), (_, u) in zip(x, y) if t != u]; wordless = all(k.startswith('tool') or k == 'command_output' for k, _, _ in cut); out = sum(len(re.findall(r'out-\S+-\d+', t)) for k, t in y if k == 'tool_result')
            say_(len(x) == len(y) and wordless and (bool(cut) == (s.label != 'tn')) and (out > 0) == (s.label == 'tn'), '%s: only its tool output went' % s.label, [len(x), len(y), cut, out])
        right(f, 'trimmed', ss); up(f); import_all(rig); time.sleep(1); right(f, 'a start, an import', ss); say_({s.label: texts(rig, s.id, True) for s in ss} == after, 'an import puts nothing back and adds nothing')
        c = rig.cli('import-chats'); right(f, 'import-chats', ss); L.rig = rig
        for s in ss[:2]: on(f, s); tool(s, 20); f.kill(s)
        right(f, 'gone on with', ss); print('  its tool output', {s.label: [t[:40] for k, t in texts(rig, s.id, True) if k == 'tool_result'] for s in ss})
        s = S_['tp']; rig.launch('claude', None, resume=s.id, transport='pty'); time.sleep(5); L.rewind(s, 2); say(s, False); f.kill(s); right(f, 'rewound', ss)
        k = S(rig, 'kf', 'stream'); ids = [i[2] for i in item_list(rig, S_['tf'].id) if 'ask-tf-03x' in i[1]]; k.id = rig.bus('launch.fork', {'sessionId': S_['tf'].id, 'atMessageId': ids[0]})['sessionId']; k.sent = {}; k.chat = S_['tf'].chat[:4]; rig.settled(k.id); f.add(k, 'kf'); say(k, False); f.kill(k); ss.append(k); right(f, 'forked', ss); up(f); import_all(rig); right(f, 'a start', ss)
        if os.environ.get('H_BACK'):
            rig.stop(); use(os.environ['H_BACK']); rig.start(); import_all(rig); time.sleep(1); right(f, 'back on ' + os.environ['H_BACK'], ss); on(f, S_['th'], False); f.kill(S_['th']); right(f, 'a message there', ss); rig.stop(); use(b); rig.start(); import_all(rig); time.sleep(1); right(f, 'and on %s again' % b, ss)
        rig.stop(); rig.drop_chats(); rig.start(); import_all(rig); time.sleep(2); right(f, 'empty chats.db', ss); panics(rig)
    finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
  if case == 'doubt':
    for flow_ in ('none-other-after', 'clear-other-idle', 'first-other'):
        f = restore(flow_, 'c27', STORE + '/%s-c27.tgz' % flow_); rig = f.rig
        try:
            use(b); rig.start(); import_all(rig); time.sleep(1); had = {s.label: [w for k, t in texts(rig, s.id) for w in words(k, t)] for s in f.ss}; rig.stop(); t = next(s for s in f.ss if s.label == 'T'); older(rig, [t.id], 99); rig.start(); import_all(rig); time.sleep(1); print(flow_, had); keep(rig, 0, 30); up(f); settle(rig); say_(all([w for k, x in texts(rig, s.id) for w in words(k, x)] == had[s.label] for s in f.ss), flow_ + ': words stay when tool output goes'); up(f); keep(rig, 30); got = listing(f, 'after 30 days', f.ss); o = next(s for s in f.ss if s.label == 'O'); say_(got['O'] == 'kept' and [w for k, x in texts(rig, o.id) for w in words(k, x)] == had['O'], flow_ + ': O has its words'); up(f); import_all(rig); time.sleep(1); listing(f, 'a start, an import', f.ss); print('  outside', [c.get('id', '')[:6] for c in ask(rig, 'sessions.outside').get('conversations', [])]); panics(rig)
        finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
  if case == 'back':
    try:
        folder = rig.root + '/backups'; os.makedirs(folder); rig.start(); S_ = {}
        for n, how in (('bp', 'pty'), ('bh', 'stream'), ('bn', 'pty'), ('bc', 'pty')): s = S_[n] = begin(f, n, how); tool(s, 40); say(s, False)
        rig.say(S_['bc'].id, '/clear'); time.sleep(4); say(S_['bc'], False); ss = list(S_.values()); [f.kill(s) for s in ss]; time.sleep(2); rig.stop(); older(rig, [S_[n].id for n in ('bp', 'bh', 'bc')], 99); rig.start(); import_all(rig); keep(rig, 30, 0, folder); got = listing(f, 'after 30 days', ss); print('  files', os.listdir(folder), 'Claude\'s own', {f.N.get(i, i[:6]): len(x) for i, x in rig.files().items()}); up(f); import_all(rig); time.sleep(1); listing(f, 'a start, an import', ss)
        file = [folder + '/' + x for x in os.listdir(folder) if x.endswith('.db')][0]; r = ask(rig, 'chats.importBackup', {'path': file}); settle(rig); listing(f, 'brought back', ss); right(f, 'brought back', ss); up(f); import_all(rig); time.sleep(1); right(f, 'a start, an import', ss); rig.cli('import-chats'); right(f, 'import-chats', ss); settle(rig, 10); listing(f, 'is it due again', ss)
        for s in ss[:2] + ss[3:]: on(f, s, False); f.kill(s)
        right(f, 'gone on with', ss); up(f); import_all(rig); time.sleep(1); right(f, 'a start', ss); r = ask(rig, 'chats.importBackup', {'path': file}); settle(rig); right(f, 'the same backup once more', ss); rig.stop(); rig.drop_chats(); rig.start(); import_all(rig); time.sleep(2); right(f, 'empty chats.db', ss); r = ask(rig, 'chats.importBackup', {'path': file}); settle(rig); right(f, 'and the backup', ss); panics(rig)
    finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
