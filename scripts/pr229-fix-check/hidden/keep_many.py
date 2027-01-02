#!/usr/bin/env python3
"""150 chats, 120 of them 99 days old, and something happens while the old ones go.   H_NEXT=e5 keep_many.py <how>
whole | kill | change (to forever) | longer (to 200 days) | nofolder | gone | ro | full | killfolder | importing | killtrim | folder
Nobody may be half gone; without a good backup nobody may go; what stays is as it was. Run through ns.sh: it mounts."""
import os, sys, re
os.environ.setdefault('COV_ROOTS', '/home/user/rev/roots/hidden'); sys.path.insert(0, '/home/user/rev/ida')
from ida_lib import *
how = sys.argv[1]; b = os.environ['H_NEXT']; setattr(rig_module, 'BIN', '/home/user/rev/bin/' + b); rig = IdaRig('keepmany-%s-%s' % (how, b)); n, old_n = int(os.environ.get('H_N', 150)), int(os.environ.get('H_OLD', 120)); BAD = []
def say_(ok, what, why=''): ok or BAD.append(what); print('%-4s %s %s' % ('ok' if ok else 'FAIL', what, '' if ok else '| ' + str(why)[:700]), flush=True)
def db(name): return sqlite3.connect('file:%s/data/%s.db?mode=ro' % (rig.root, name), uri=True)
def ask(m, p=None):
    try: return rig.bus(m, p or {})
    except Exception as e: return {'error': str(e)[:300]}
def state():
    c, s = db('chats'), db('state'); ch = {}
    for sid, rid, seq in c.execute('select session_id, rowid, seq from chats'): ch[sid] = c.execute("select count(*), sum(length(body)), sum(kind in ('user_message','assistant_text')) from items where chat=?", (rid,)).fetchone()
    orphans = c.execute('select count(*) from items where chat not in (select rowid from chats)').fetchone()[0]; r = {x for x, in s.execute('select id from sessions')}; c.close(); s.close(); return ch, r, orphans
def history():
    h, cur = set(), ''
    while True:
        p = rig.http('GET', '/history?limit=200' + ('&before=' + cur if cur else ''))[1]; h |= {x['session_id'] for x in p['sessions']}; cur = p.get('next')
        if not cur: return h
def settle(wait=120):
    end = time.time() + wait; still = 0; time.sleep(.5)
    while time.time() < end and still < 3: still = 0 if ask('chats.retention').get('going') else still + 1; time.sleep(.4)
    r = ask('chats.retention'); print('  ' + re.sub(r'/home\S*/', '', str({k: v for k, v in r.items() if v}))[:500]); return r
def set_(days, tools=0, folder='', wait=60):
    p = {'keepDays': days, 'toolOutputDays': tools, 'backupFolder': folder}; was = ask('chats.retentionPreview', p); end = time.time() + wait
    while 'still being imported' in was.get('error', '') and time.time() < end: time.sleep(.3); was = ask('chats.retentionPreview', p)
    p = dict(p); t = time.time(); r = ask('chats.setRetention', dict(p, chats=was.get('chats', 0), toolOutputs=was.get('toolOutputs', 0))); print('  set', p, 'preview', was, '->', {k: r.get(k) for k in ('error', 'held', 'unconfirmed', 'going') if r.get(k)}, '%.1f s' % (time.time() - t)); return r
def words(id): return [str(i.get('text')) for i in rig.http('GET', '/sessions/%s/conversation?limit=100000' % id)[1].get('items', []) if i['kind'] in ('user_message', 'assistant_text')]
def judge(when, want=None):
    ch, r, orphans = state(); h = history(); part = [i[:8] for i in ids if len({i in ch, i in r, i in h}) > 1]; gone = [i for i in old if i not in ch]; less = [i[:8] for i in ch if i in first and (ch[i][0], ch[i][2]) != (first[i][0], first[i][2])]
    say_(not part and not orphans, when + ': nobody is half gone', [part[:5], len(part), 'items without a chat', orphans]); say_(not less, when + ': who is there has all items', less[:5]); say_(all(i in ch for i in young), when + ': no young one went'); print('  %s: %d of %d old ones gone' % (when, len(gone), len(old)))
    if want is not None: say_(len(gone) == want, when + ': %s old ones are gone' % want, len(gone))
    return gone
def backed(folder):
    got = set()
    for x in os.listdir(folder):
        if x.endswith('.db'): c = sqlite3.connect('file:%s/%s?mode=ro' % (folder, x), uri=True); got |= {i for i, in c.execute("select session_id from chats where agent_id=''")}; c.close()
    return got
try:
    rig.seed(); d = rig.projects(); c = rig.db(); cols = [r[1] for r in c.execute('pragma table_info(sessions)')]; now = int(time.time()); ids, want_words = [], {}
    for i in range(n):
        id = str(uuid.uuid5(uuid.NAMESPACE_OID, 'k%d' % i)); ids.append(id); rows, par = [], None; at = now - (99 * 86400 if i < old_n else 2 * 86400) + i * 60; want_words[id] = []
        def add(kind, content, **more):
            global par_
            u = str(uuid.uuid4()); rows.append(dict(dict(parentUuid=par_, isSidechain=False, type=kind, uuid=u, timestamp=time.strftime('%Y-%m-%dT%H:%M:%S.000Z', time.gmtime(at + len(rows))), sessionId=id, cwd='/x', version='2.1.358', message=dict(role=kind, content=content) if kind == 'user' else dict(id='msg_' + uuid.uuid4().hex, type='message', role='assistant', model='m', content=content)), **more)); par_ = u
        par_ = None
        for k in range(8):
            add('user', 'chat%d asks %d' % (i, k)); t = 'toolu_%d_%d' % (i, k); add('assistant', [dict(type='tool_use', id=t, name='Bash', input=dict(command='echo %d' % k))]); add('user', [dict(type='tool_result', tool_use_id=t, content='out-%d-%d ' % (i, k) + 'z' * int(os.environ.get('H_OUT', 20000)))]); add('assistant', [dict(type='text', text='chat%d says %d' % (i, k))]); want_words[id] += ['chat%d asks %d' % (i, k), 'chat%d says %d' % (i, k)]
        path = d + '/%s.jsonl' % id; open(path, 'w').write(''.join(json.dumps(r) + '\n' for r in rows)); os.utime(path, (at + 40, at + 40))
        row = dict(id=id, name='project', project='project', cwd=rig.project, worktree_path=rig.project, state='working', created_at=at, last_event_at=at + 40, tool_call_count=8, transcript_path=path, provider='claude', transport='pty', first_prompt='chat%d asks 0' % i, user_prompt_count=8, ended_at=at + 40); row = {k: v for k, v in row.items() if k in cols}
        c.execute('insert into sessions (%s) values (%s)' % (','.join(row), ','.join('?' * len(row))), list(row.values()))
    c.commit(); c.close(); old, young = ids[:old_n], ids[old_n:]; rig.start()
    if how == 'importing':
        rig.http('POST', '/chats/import'); r = set_(30, wait=0); print('  while it imports:', rig.importing()); first = {}
    while True:
        rig.http('POST', '/chats/import'); time.sleep(1)
        while rig.importing().get('running'): time.sleep(.3)
        if len(state()[0]) >= n or how == 'importing': break
    first = state()[0] if how != 'importing' else {i: (32, 0, 16) for i in state()[0]}; print('  %d chats saved, %d MB' % (len(first), os.path.getsize(rig.root + '/data/chats.db') // 10 ** 6))
    folder = rig.root + '/backups'; mount = None
    if how in ('gone', 'ro', 'full', 'killfolder', 'folder', 'nofolder'): os.makedirs(folder)
    if how == 'full': subprocess.run(['mount', '-t', 'tmpfs', '-o', 'size=600k', 'tmpfs', folder], check=True); mount = folder
    if how == 'ro': subprocess.run(['mount', '-t', 'tmpfs', '-o', 'size=200m', 'tmpfs', folder], check=True); mount = folder; subprocess.run(['mount', '-o', 'remount,ro', folder], check=True)
    if how == 'nofolder': set_(30, 0, rig.root + '/nowhere'); settle(20); judge('a folder that is not there', 0)
    elif how == 'gone':             # it is taken away between the choice and the work: agreed to for ever first
        set_(0, 0, folder); os.rmdir(folder); set_(30, 0, folder); settle(20); judge('its folder went away', 0); rig.restart(); time.sleep(3); settle(70); judge('a start', 0); os.makedirs(folder); set_(0, 0, folder); set_(30, 0, folder); settle(); g = judge('the folder is back', len(old)); say_(set(g) <= backed(folder), 'every one that went is in a backup')
    elif how in ('ro', 'full'):
        set_(30, 0, folder); settle(20); judge(how, 0); print('  in the folder', os.listdir(folder)); rig.restart(); time.sleep(3); settle(70); judge('a start', 0)
    elif how == 'folder': set_(30, 0, folder); settle(); g = judge('with a backup', len(old)); say_(set(g) <= backed(folder), 'every one that went is in a backup'); r = ask('chats.importBackup', {'path': folder + '/' + os.listdir(folder)[0]}); settle(); judge('brought back', 0); say_(all(words(i) == want_words[i] for i in old[::7]), 'with their words')
    elif how in ('kill', 'killfolder', 'killtrim'):
        ask_ = (0, 30, '') if how == 'killtrim' else (30, 0, folder if how == 'killfolder' else ''); set_(*ask_)
        for wait in [float(x) for x in os.environ.get('H_WAITS', '.3 .6 1 .2').split()]:
            time.sleep(wait); rig.kill(); ch, r, o = state(); print('  killed after %.1f s: %d chats, %d rows, %d items of nobody, trimmed %s' % (wait, len(ch), len(r), o, db('chats').execute('select count(*) from trimmed').fetchone()[0] if b != 'f2' else '-'), os.listdir(folder) if how == 'killfolder' else ''); rig.start(); time.sleep(.5)
        settle(150); time.sleep(62); settle(60); g = judge('killed four times', len(old) if how != 'killtrim' else 0)
        if how == 'killfolder': say_(set(g) <= backed(folder), 'every one that went is in a backup', len(set(g) - backed(folder))); print('  in the folder', [x[-22:] for x in os.listdir(folder)])
        if how == 'killtrim': c_ = db('chats'); left = c_.execute("select count(*) from items i join chats c on c.rowid=i.chat where c.session_id in (%s) and i.kind='tool_result' and i.body like '%%zzzz%%'" % ','.join("'%s'" % i for i in old)).fetchone()[0]; c_.close(); print('  old outputs left', left); say_(all(words(i) == want_words[i] for i in ids[::5]), 'every word is there')
    elif how in ('change', 'longer'):
        set_(30); time.sleep(.6); set_(0 if how == 'change' else 200); k = len([i for i in old if i not in state()[0]]); settle(); g = judge('changed while it runs'); say_(len(g) <= k + 1, 'it stopped there', [k, len(g)]); rig.restart(hard=False); time.sleep(65); settle(20); judge('a start', len(g))
    elif how == 'importing': settle(); judge('after the import')
    else: set_(30); settle(); judge('all', len(old)); rig.restart(hard=False); rig.http('POST', '/chats/import'); time.sleep(5); settle(20); judge('a start and an import', len(old))
    left = [i for i in ids if i in state()[0]]; say_(all(words(i) == want_words[i] for i in left[::6]), 'the chats that stay have their words'); print('  panicked', open(rig.root + '/serve.log').read().count('panicked'), '| Claude\'s own files', len(os.listdir(d)))
finally:
    rig.close(); subprocess.run(['umount', folder]) if 'mount' in globals() and mount else None; shutil.rmtree(rig.root, ignore_errors=True)
