#!/usr/bin/env python3
"""How long History, a start and the import take with many sessions.
COV_BIN=... scale.py <rows> <null|root> <files in the folder> <sessions with a file there>
Made-up rows: `null` is what versions before the account column, and hooks of
Claudes begun by hand, left (config_root NULL); each tenth row has a list of 20
transcripts. The sessions with a file counted one prompt more than it has. H_PAD=<kB>: how long each file is."""
import os, sys
os.environ.setdefault('COV_ROOTS', '/home/user/rev/roots/hidden')
sys.path.insert(0, '/home/user/rev/ida')
from ida_lib import *
n, kind, files, used = int(sys.argv[1]), sys.argv[2], int(sys.argv[3]), int(sys.argv[4]); build = os.path.basename(BIN)
rig = IdaRig('scale-%s-%s' % ('-'.join(sys.argv[1:]), build))
def clock(what, f): t = time.time(); r = f(); print('%-34s %7.2f s' % (what, time.time() - t), flush=True); return r
def walk():
    got, before = 0, None
    while True:
        s, page = rig.http('GET', '/history?limit=200' + ('&before=' + before if before else ''), timeout=300); got += len(page['sessions']); before = page.get('next')
        if not before: return got
try:
    rig.seed(); c = rig.db(); cols = [r[1] for r in c.execute('pragma table_info(sessions)')]; now = int(time.time()); d = rig.projects(); mine = []
    for i in range(files):
        id = str(uuid.uuid5(uuid.NAMESPACE_OID, 'f%d' % i)); t = Tree('f%d' % i); p = t.user(None); t.reply(p); r = t.lines() + json.dumps(dict(type='attachment', attachment=dict(type='pad', text='x' * 1000 * int(os.environ.get('H_PAD', 0))))) + '\n'; open(d + '/%s.jsonl' % id, 'w').write(r); mine.append(id)
    for i in range(n):
        has = i < used; id = mine[i] if has else str(uuid.uuid5(uuid.NAMESPACE_OID, 'r%d' % i)); at = now - 40 - i * 60; path = d + '/%s.jsonl' % id
        row = dict(id=id, name='project', project='project', cwd=rig.project, worktree_path=rig.project, state='working', created_at=at - 2000000, last_event_at=at, tool_call_count=1, transcript_path=path, provider='claude', transport='pty', first_prompt='made up', user_prompt_count=2, ended_at=at, config_root=None if kind == 'null' and i % 2 else rig.home + '/.claude')
        if i % 10 == 0: row['earlier_transcripts'] = json.dumps([d + '/%s.jsonl' % uuid.uuid5(uuid.NAMESPACE_OID, 'e%d-%d' % (i, k)) for k in range(20)])
        row = {k: v for k, v in row.items() if k in cols}; c.execute('insert into sessions (%s) values (%s)' % (','.join(row), ','.join('?' * len(row))), list(row.values()))
    c.commit(); c.close(); print('%s: %d rows (%s), %d files' % (build, n, kind, files))
    clock('start', rig.start); clock('first page of History', lambda: rig.http('GET', '/history?limit=50')); print(clock('all of History', walk), 'rows'); clock('and again', walk); clock('the sessions list', lambda: rig.http('GET', '/sessions?include_archived=true&include_empty=true', timeout=300))
    clock('open one chat', lambda: rig.http('GET', '/sessions/%s/conversation' % mine[used // 2], timeout=300)) if used else None
    rig.http('POST', '/chats/import'); t = time.time(); slow = 0
    while time.time() - t < float(os.environ.get('H_WAIT', 400)):
        time.sleep(.5); a = time.time(); rig.http('GET', '/history?limit=50', timeout=300); slow = max(slow, time.time() - a)
        if not rig.importing().get('running'): break
    s = rig.importing(); print('%-34s %7.2f s (still running: %s; slowest page of History meanwhile %.2f s)' % ('import of all', time.time() - t, s.get('running'), slow), {k: s[k] for k in ('saved', 'gone', 'waiting')}); print('panicked', open(rig.root + '/serve.log').read().count('panicked'))
finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
