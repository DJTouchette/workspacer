#!/usr/bin/env python3
"""2000 chats with Claude's mark round a long message, saved and indexed by f2; then the next build starts on them: how
long until a search finds all, is the index written anew?   H_NEXT=e4 marks_many.py [n]"""
import os, sys
os.environ.setdefault('COV_ROOTS', '/home/user/rev/roots/hidden'); sys.path.insert(0, '/home/user/rev/ida')
from ida_lib import *
import urllib.parse
n = int((sys.argv[1:] or ['2000'])[0]); nxt = os.environ['H_NEXT']; rig = IdaRig('marksmany-%s' % nxt); use = lambda b: setattr(rig_module, 'BIN', '/home/user/rev/bin/' + b)
def find(q):
    got, cur = 0, ''
    while True:
        s, r = rig.http('GET', '/search?limit=50&q=' + urllib.parse.quote(q) + ('&cursor=' + urllib.parse.quote(cur) if cur else ''), timeout=300); got += len(r['results']); cur = r.get('next')
        if not cur or not r['results']: return got, r.get('incomplete')
def first(q): t = time.time(); s, r = rig.http('GET', '/search?q=' + urllib.parse.quote(q), timeout=300); return round(time.time() - t, 2), len(r['results']), sum('pasted_content id' in x['snippet'] for x in r['results']), r.get('incomplete')
def index():
    c = sqlite3.connect('file:%s/data/chats.db?mode=ro' % rig.root, uri=True); t = [x for x, in c.execute("select name from sqlite_master where name like 'search_%' and type='table'")]; out = {x: c.execute('select count(*) from ' + x).fetchone()[0] for x in t}; o = c.execute('select count(*) from items').fetchone()[0]; tagged = c.execute("select count(*) from items where body like '%<pasted_content id=%'").fetchone()[0]; c.close(); return out, 'items', o, 'of them with the mark', tagged, 'kB', os.path.getsize(rig.root + '/data/chats.db') // 1000
try:
    rig.seed(); d = rig.projects(); c = rig.db(); cols = [r[1] for r in c.execute('pragma table_info(sessions)')]; now = int(time.time())
    body = '\n'.join('row %d of a long text about fences and gates' % i for i in range(25))
    for i in range(n):
        id = str(uuid.uuid5(uuid.NAMESPACE_OID, 'm%d' % i)); rows = []; par = None
        for k in range(6):
            for who in ('user', 'assistant'):
                u = str(uuid.uuid4()); text = ('\n\n<pasted_content id="ab%02d">\nchat%d word%d\n%s\n</pasted_content id="ab%02d">\n' % (i % 90, i, k, body, i % 90)) if who == 'user' and k % 2 == 0 else '%s %d in chat%d' % (who, k, i)
                rows.append(dict(parentUuid=par, isSidechain=False, type=who, uuid=u, timestamp=time.strftime('%Y-%m-%dT%H:%M:%S.000Z', time.gmtime(now - 900000 + i * 300 + k * 2)), sessionId=id, cwd='/x', version='2.1.358', message=dict(role='user', content=text) if who == 'user' else dict(id='msg_' + uuid.uuid4().hex, type='message', role='assistant', model='m', content=[dict(type='text', text=text)]))); par = u
        path = d + '/%s.jsonl' % id; open(path, 'w').write(''.join(json.dumps(r) + '\n' for r in rows)); at = now - 900000 + i * 300
        row = dict(id=id, name='project', project='project', cwd=rig.project, worktree_path=rig.project, state='working', created_at=at, last_event_at=at + 12, tool_call_count=1, transcript_path=path, provider='claude', transport='pty', first_prompt=json.loads(open(path).readline())['message']['content'][:500], user_prompt_count=6, ended_at=at + 20); row = {k: v for k, v in row.items() if k in cols}
        c.execute('insert into sessions (%s) values (%s)' % (','.join(row), ','.join('?' * len(row))), list(row.values()))
    c.commit(); c.close(); use('f2'); t = time.time(); rig.start(); print('f2: start %.1f s' % (time.time() - t)); rig.http('POST', '/chats/import'); time.sleep(1)
    while rig.importing().get('running'): time.sleep(.5)
    while first('chat%d' % (n // 2))[3]: time.sleep(.5)
    print('f2: all saved and indexed after %.1f s' % (time.time() - t)); print('  f2', first('fences gates'), first('chat7 word2'), find('pasted_content id')); rig.stop(); was = index(); print('  index', was)
    for b in (nxt, nxt):
        use(b); t = time.time(); rig.start(); up = time.time() - t; t = time.time(); print('%s: start %.2f s; the first search %s, %.2f s after it' % (b, up, first('fences gates'), time.time() - t)); print('  one chat', first('chat7 word2'), ' the mark', first('pasted_content'), ' all pages of the mark %s' % (find('pasted_content'),)); t = time.time(); rig.http('POST', '/chats/import')
        while rig.importing().get('running'): time.sleep(.2)
        print('  an import of all %.1f s' % (time.time() - t)); h = rig.http('GET', '/history?limit=50')[1]['sessions']; print('  titles with the mark', sum('pasted_content' in str(x.get('first_prompt')) for x in h), 'of', len(h), repr(h[0].get('first_prompt'))[:60]); time.sleep(3); rig.stop(); now_ = index(); print('  index', now_, 'the same as f2 left' if now_[0] == was[0] else 'CHANGED')
    rig.drop_chats() if hasattr(rig, 'drop_chats') else [os.remove(x) for x in glob.glob(rig.root + '/data/chats.db*')]; t = time.time(); rig.start(); rig.http('POST', '/chats/import'); time.sleep(1)
    while rig.importing().get('running') or first('chat7 word2')[3]: time.sleep(.5)
    print('%s from an empty chats.db: all saved and indexed after %.1f s' % (nxt, time.time() - t), find('pasted_content'), first('fences gates')); print('  panicked', open(rig.root + '/serve.log').read().count('panicked'))
finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
