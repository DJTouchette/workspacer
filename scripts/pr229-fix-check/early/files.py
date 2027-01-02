#!/usr/bin/env python3
"""Turns whose tools write files (Write, Edit, Bash) and that end well or in an API error, with a message of ours waiting behind them; the engine, Claude or both are
killed as the turn ends and the file items and the error are put into the chat.   files.py <engine|claude|both|none> <ok|400|529> [tries=5]
Each message once (or told once), the error and the file items once, before and behind one more start; no file item or error is the proof that Claude has ours."""
from lib import *
from collections import Counter
victim, how = sys.argv[1:3]; tries = int((sys.argv[3:] or ['5'])[0]); rig = ERig('files-%s-%s' % (victim, how), retries=2)
def pid():
    for p in filter(str.isdigit, os.listdir('/proc')):
        try: a = open('/proc/%s/cmdline' % p, 'rb').read(); e = open('/proc/%s/environ' % p, 'rb').read()
        except OSError: continue
        if s.id.encode() in a and b'wks-shim' not in a and ('HOME=' + rig.home).encode() in e: return int(p)
def rows():
    out = []
    for l in rig.last_rows(10 ** 6):
        try: out.append(json.loads(l))
        except ValueError: pass
    return out
def text(r): c = (r.get('message') or {}).get('content'); return c if isinstance(c, str) else '\n'.join(p.get('text') or '' for p in c or [] if isinstance(p, dict))
def asked(): return '\n'.join(text(r) for r in rows() if r.get('type') == 'user' and not r.get('isMeta'))
def errors(): return [text(r) for r in rows() if r.get('isApiErrorMessage')]
def look(): return [i for i in rig.items(s.id)]
def brief(items):
    out = []
    for i in items:
        k = i['kind']; t = str(i.get('text') or i.get('content') or i.get('name') or '')
        out.append('file %s/%s' % (os.path.basename(str(i.get('path') or i.get('id'))), i.get('via')) if k == 'file' else 'ERROR(%s)' % ('field' if i.get('error') else 'text') if t.startswith('⚠️ Error') else '%s %s' % (k, ' '.join(re.findall(r'(?:ask|said)-[a-z0-9]+-\d+x', t)) or t[:45].replace('\n', ' ')))
    return out
def judge(items, when):
    users = '\n'.join(str(i.get('text')) for i in items if 'user' in i['kind']); notes = [i['text'] for i in items if re.search(r'Claude (may not have got|did not get|stopped before)', str(i.get('text')))]
    files = Counter((os.path.basename(i['path']), i['via'], str((i.get('by') or {}).get('tool_use_id'))) for i in items if i['kind'] == 'file'); errs = sum(str(i.get('text') or '').count('⚠️ Error') for i in items if i['kind'] == 'assistant_text'); got = asked(); bad = []
    for w in (w0, w1):
        if users.count('ask-' + w) != 1: bad.append('%s: %d times in the chat' % (w, users.count('ask-' + w)))
        if got.count('ask-' + w) > 1: bad.append('%s: %d times at Claude' % (w, got.count('ask-' + w)))
    if victim in ('engine', 'none') and 'ask-' + w1 not in got: bad.append('ours never went to Claude, which lives')
    if ('ask-' + w1 in got) == bool(notes): bad.append('Claude %s ours, notices %s' % ('has' if 'ask-' + w1 in got else 'has not', notes))
    if max(files.values(), default=0) > 1: bad.append('a file doubled: %s' % files)
    of = lambda f, via: sum(k[:2] == (os.path.basename(f), via) for k in files)
    if of(made[0], 'tool') != 2: bad.append('the file of Write and Edit stands %d times' % of(made[0], 'tool'))        # one for each call
    if errs != len(errors()) - e0: bad.append('%d errors in the chat, %d written by Claude' % (errs, len(errors()) - e0))
    print('   %s: folder file %s, errors %d%s' % (when, of(made[2], 'folder'), errs, ''.join(' | ' + b for b in bad)), flush=True); FAILS.extend('%d %s: %s' % (n, when, b) for b in bad); return not bad
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); rig.watch(s.id); s.turn(check=False); time.sleep(1); shown = False
    for n in range(tries):
        made = [rig.project + '/%s%d.txt' % (x, n) for x in ('write', 'write', 'bash')]; c0 = len(look()); e0 = len(errors()); p = pid()
        w0, t0 = s.prompt(['CALL Write ' + json.dumps({'file_path': made[0], 'content': 'one\n'}), 'CALL Edit ' + json.dumps({'file_path': made[0], 'old_string': 'one', 'new_string': 'two'}), 'CALL Bash ' + json.dumps({'command': 'echo three > %s' % made[2]}), 'WAIT 2'] + ['ENDFAIL ' + how] * (how != 'ok'))
        rig.say(s.id, t0); until(lambda: os.path.exists(made[2]), 20, .02); time.sleep(.9); w1, t1 = s.prompt(); rig.say(s.id, t1)
        over = until(lambda: len(errors()) > e0 if how != 'ok' else any('said-' + w0 in text(r) for r in rows()[-14:] if r.get('type') == 'assistant'), 40, .005); after = (0, .05, .2, .6, 1.5)[n % 5]; time.sleep(after)
        had = 'ask-' + w1 in asked(); print('%d: the turn is over: %s; +%d ms: Claude %s begun ours' % (n, over, after * 1000, 'has' if had else 'has not'), flush=True)
        if victim in ('claude', 'both'): os.kill(p, 9)
        if victim in ('engine', 'both'): rig.kill(); time.sleep(.5); rig.start()
        time.sleep(13); now = look()[c0:]; ok = judge(now, 'after'); ok and shown or print('     ', brief(now)); shown = True
        if n == 0: print('     ', [json.dumps(i)[:420] for i in now if i['kind'] == 'file' or i.get('error')])
        victim in ('engine', 'none') and say_(rig.until_mode(12, 'input'), 'at rest'); rig.stop(); time.sleep(.5); rig.start(); time.sleep(3); again = look()[c0:]; same = judge(again, 'started once more'); (ok and same) or print('     ', brief(again))
        if rig.row(s.id).get('mode') in ('stopped', None): w, t = s.prompt(); rig.launch('claude', t, resume=s.id, transport='pty'); rig.has(s.id, 'said-' + w, 25)
        rig.until_mode(20, 'input'); time.sleep(1)
finally: finish(rig, 'files ' + ' '.join(sys.argv[1:]))
