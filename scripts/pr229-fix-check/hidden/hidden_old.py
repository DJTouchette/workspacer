#!/usr/bin/env python3
"""Can a chat be saved with an empty provider although the session has older words, so that all of it is hidden from the next
start on?   H_NEXT=e8|m2 hidden_old.py <case>-<state>     Nothing is imported or read before; then a start, an import, a read.
case: gone (its files moved away, resumed with a message) | claude (Claude killed within a second) | engine (kill -9 of the engine and the agent)
      | once (only resumed) | open0 | open2 (the session is stopped, and a message of it is open in state.db: waiting, typed) | openfile (open0, files moved away) | goneall, openall (and the engine's own copies)
state: clear1 | first-other | none-other-after (c27, nothing saved) | ta | ha (f2, a saved chat) | bare-ta (the same without chats.db) | codex"""
from keep import *
case, state = sys.argv[1].split('-', 1); b = NEXT; import marks
if state == 'codex':
    f = F('hiddenold-%s-%s' % (sys.argv[1], b), 'c27'); rig = f.rig; use('m2'); rig.start(); t = S(rig, 'cx', 'pty'); t.sent = {}; w, x = t.prompt(); put(t, w, x); t.id = rig.launch('codex', x, transport='pty'); say_(answered(rig, w), 'codex begun'); time.sleep(3); f.add(t, 'T'); say(t, False); f.kill(t); time.sleep(1); rig.stop(); rig.drop_chats()
elif state in ('ta', 'ha', 'bare-ta'):
    f = marks.load('f2'); rig = f.rig; t = next(s for s in f.ss if s.label == state[-2:]); state == 'bare-ta' and rig.drop_chats()
else: f = restore(state, 'c27', STORE + '/%s-c27.tgz' % state); rig = f.rig; t = next(s for s in f.ss if s.label == 'T')
old = [w for w in t.chat]; files = [p for p in glob.glob(rig.home + '/.claude/projects/*/*.jsonl') + glob.glob(rig.home + '/.codex/sessions/**/*.jsonl', recursive=True) if any(w in open(p).read() for w in old)]
def table(): return bool(sql(rig, "select 1 from sqlite_master where name='unsent'"))
def saved_():
    if not os.path.exists(rig.root + '/data/chats.db'): return 'no chats.db'
    return [dict(provider=r['provider'], cwd=bool(r['cwd']), seq=r['seq'], items=r['n']) for r in chats(rig, "select provider, cwd, seq, (select count(*) from items i where i.chat=c.rowid) n from chats c where session_id=? and agent_id=''", t.id)]
def words_(when):
    ws = [w for k, x in texts(rig, t.id) for w in words(k, x)]; missing = [w for w in old if w not in ws]; twice = sorted({w for w in ws if ws.count(w) > 1}); print('  %-22s missing %s, twice %s, the message shown %d, saved %s' % (when, missing, twice, ws.count('ask-zz-01x'), saved_()), flush=True); return missing, ws.count('ask-zz-01x')
def kill_agent():
    want = ('HOME=' + rig.home).encode()
    for p in filter(str.isdigit, os.listdir('/proc')):
        try:
            if want in open('/proc/%s/environ' % p, 'rb').read().split(b'\0') and int(p) not in (os.getpid(), rig.serve.pid, rig.fake.pid): os.kill(int(p), 9)
        except (OSError, PermissionError): pass
def message(step):
    if not table(): sql(rig, 'create table if not exists unsent (nth INTEGER PRIMARY KEY, session_id TEXT NOT NULL, id TEXT NOT NULL, sent_at INTEGER NOT NULL, text TEXT NOT NULL, step INTEGER NOT NULL, stint TEXT, UNIQUE (session_id, id))', write=True)
    sql(rig, "insert into unsent (session_id, id, sent_at, text, step, stint) values (?, 'made-up-id', ?, 'ask-zz-01x\nSAY said-zz-01x', ?, '')", t.id, int(time.time() * 1000), step, write=True)
try:
    away = rig.root + '/away'; os.makedirs(away, exist_ok=True)
    if case in ('goneall', 'openall'):        # the engine's own copies, too; they come back together
        cop = rig.root + '/data/transcripts'; os.path.isdir(cop) and shutil.move(cop, rig.root + '/copies')
    if case in ('gone', 'openfile', 'goneall', 'openall'): [shutil.move(p, away + '/%d' % n) for n, p in enumerate(files)]
    if case.startswith('open'): message(2 if case == 'open2' else 0)
    if os.environ.get('H_ZERO'): sql(rig, 'update sessions set user_prompt_count=0, tool_call_count=0, first_prompt=NULL, title=NULL, transcript_copy=NULL, last_turn=NULL where id=?', t.id, write=True); sql(rig, 'delete from events where session_id=?', t.id, write=True)      # as an engine left it that gave its hooks to another session
    if os.environ.get('H_NOSTATE'): [os.remove(p) for p in glob.glob(rig.root + '/data/state.db*')]      # lost or damaged: History is made anew from chats.db
    use(b); rig.start()
    time.sleep(float(os.environ.get('H_WAIT', 0)))
    if os.environ.get('H_READ'): print('  read before', len(item_list(rig, t.id)), 'provider in the row', rig.row(t.id).get('provider'))
    if not case.startswith('open'):
        try: rig.launch('codex' if state == 'codex' else 'claude', 'ask-zz-01x\nSAY said-zz-01x', resume=t.id, transport=t.transport)
        except Refused as e: print('  refused', str(e)[:200])
        if case == 'claude': time.sleep(.6); f.kill(t)
        if case == 'engine': time.sleep(.6); rig.kill(); kill_agent(); time.sleep(.5); print('  killed: saved', saved_(), 'open', len(sql(rig, 'select * from unsent')) if table() else '-'); rig.start()
    time.sleep(5); print('  before the stop: saved', saved_(), 'files', len(files)); rig.stop(); provider = saved_(); rig.start(); time.sleep(3); words_('a start'); import_all(rig); time.sleep(1); words_('an import')
    if case in ('gone', 'openfile', 'goneall', 'openall'): [shutil.move(away + '/%d' % n, p) for n, p in enumerate(files)]; rig.restart(hard=False); import_all(rig); time.sleep(2); words_('the files are back')
    missing, n = words_('at last'); print('  History', t.id in lists_of(rig)); panics(rig); say_(not missing, '%s %s: the old words are there' % (sys.argv[1], b), missing); print('  %s the message is shown %d times' % ('ok  ' if n == 1 else 'NOTE', n)); print('  %s provider %s' % ('EMPTY' if "'provider': ''" in str(provider) + str(saved_()) else 'ok  ', provider))
finally: rig.close(); [h.quit() for h in f.hands]; shutil.rmtree(rig.root, ignore_errors=True)
