#!/usr/bin/env python3
"""A chat with API errors and tools that write files: each error and each file item once, no word gone, over a start, kill -9,
an import, a message on, H_BACK and back, an empty chats.db.   H_NEXT=e10 errfiles.py"""
from keep import *
import collections
b = NEXT; f = F('errfiles-' + b, 'c27'); rig = f.rig; env_ = rig.env; rig.env = lambda: dict(env_(), WORKSPACER_AGENT_SHIM='detach'); use(b); bad = []; first = {}
def errs(it): return [i for i in it if 'error' in i['kind'] or 'API Error' in str(i.get('text')) or i.get('error')]
def call(s, *calls):
    rig.settled(s.id, 20); w, _ = s.prompt(); t = '\n'.join(['ask-' + w] + ['CALL %s %s' % (n, json.dumps(a)) for n, a in calls] + ['SAY said-' + w]); put(s, w, t); rig.say(s.id, t); say_(answered(rig, w, 30), '%s %s %s' % (s.name, w, [n for n, _ in calls])); time.sleep(2.5); rig.settled(s.id, 20)
def fail(s): rig.settled(s.id, 20); n = len(errs(rig.items(s.id))); rig.say(s.id, 'FAIL 400'); got = until(lambda: len(errs(rig.items(s.id))) > n, 25); time.sleep(1.5); rig.settled(s.id, 20); print('  error shows in', s.label, bool(got))
def look(when, same=True):
    for s in ss:
        it = rig.items(s.id); e = [(i['kind'], str(i.get('text') or i.get('message') or i.get('error'))[:50]) for i in errs(it)]; fl = [(os.path.basename(str(i.get('path'))), i.get('change'), i.get('via')) for i in it if i['kind'] == 'file']; n = collections.Counter(fl); asked = sum('FAIL 400' == str(i.get('text')).strip() for i in it); ws = [w for i in it for w in words(i['kind'], str(i.get('text')))]
        ok = ws == s.chat and len(e) == 2 and asked == 2; ok or bad.append((when, s.label)); print('  %-4s %s %s: %d words of %d, asked to fail %d, errors %d %s, files %s%s' % ('ok' if ok else 'BAD', when, s.label, len(ws), len(s.chat), asked, len(e), sorted(set(e))[:2], dict(n), '' if ws == s.chat else ' WORDS %s' % ws), flush=True)
        twice = [x for x, k in n.items() if k > first.get(s.label, n)[x]]
        if twice: bad.append((when, s.label, twice)); print('  BAD  more file items than before', twice)
        first.setdefault(s.label, n)
try:
    rig.start(); p = rig.project; print('  git there', os.path.isdir(p + '/.git')); os.path.isdir(p + '/.git') or subprocess.run('git init -q . && git -c user.name=x -c user.email=x@x commit -q --allow-empty -m x', shell=True, cwd=p, check=True)
    ss = [begin(f, 'tp', 'pty', False), begin(f, 'th', 'stream', False)]
    for s in ss:
        call(s, ('Write', dict(file_path='%s/%s-new.txt' % (p, s.name), content='one\ntwo\n'))); fail(s); call(s, ('Edit', dict(file_path='%s/%s-new.txt' % (p, s.name), old_string='one', new_string='three'))); call(s, ('Bash', dict(command='echo x > %s/%s-shell.txt' % (p, s.name), description='x'))); fail(s); say(s, False)
    look('said'); rig.restart(); time.sleep(3); look('kill -9'); up(f); import_all(rig); time.sleep(1); look('a start, an import'); [say(s, False) for s in ss]; look('a message on'); [f.kill(s) for s in ss]; up(f); import_all(rig); rig.cli('import-chats'); look('ended, imports')
    if os.environ.get('H_BACK'):
        rig.stop(); use(os.environ['H_BACK']); rig.start(); import_all(rig); time.sleep(1); look('back on ' + os.environ['H_BACK'])
        for s in ss: on(f, s, False); f.kill(s)
        look('a message there'); panics(rig); rig.stop(); use(b); rig.start(); import_all(rig); time.sleep(1); look('on %s again' % b)
    for s in ss: on(f, s, False); f.kill(s)
    look('resumed'); rig.stop(); rig.drop_chats(); rig.start(); import_all(rig); time.sleep(2); look('empty chats.db'); up(f); look('and a start'); panics(rig); say_(not bad, 'errors and files ' + b, bad)
finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
