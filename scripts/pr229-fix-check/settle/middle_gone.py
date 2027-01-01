#!/usr/bin/env python3
"""A Codex thread that went back twice is in three files: the third builds on the second, that on the first. The
second one is not there when the engine joins a turn (deleted, or moved away for a moment), or (`off`) when the chat
is opened after the machine went off in a turn. Does the chat keep what was said before?
   middle_gone.py <moment|for_good|off> [stream|pty] [copies] [first|last] [cut|zeros|zeros_t]
`first`, `last`: it is that file that is away. `cut`, `zeros`: it is there but ends in the middle, or is as long as it was
with nothing in the last third; `zeros_t`: and it has the same time as the whole one.
`copies` instead of that: nothing is missing, but a copy of each file is in archived_sessions too."""
from settle_lib import *
import shutil
how = sys.argv[1]; t = (sys.argv[2:] or ['stream'])[0]; copies = 'copies' in sys.argv; nth = 0 if 'first' in sys.argv else 2 if 'last' in sys.argv else 1; kind = next((k for k in ('cut', 'zeros', 'zeros_t') if k in sys.argv), ''); r = CodyRig('mid-%s-%s-%s-%s-%s' % (how, t, copies, nth, kind))
def goes():
    os.rename(f[nth], away)
    if kind:
        data = open(away, 'rb').read(); n = len(data) * 2 // 3; open(f[nth], 'wb').write(data[:n] + bytes(0 if kind == 'cut' else len(data) - n)); at = os.stat(away)
        if kind == 'zeros_t': os.utime(f[nth], ns=(at.st_atime_ns, at.st_mtime_ns))
def comes():
    if os.path.exists(away): os.rename(away, f[nth])
def mid(q): return next(i.get('uuid') or i.get('message_id') for i in r.items(id) if i['kind'] == 'user_message' and re.search(r'Q%d ' % q, i['text']))
def turn(q): r.say(id, 'Q%d x\nTOOL echo m-%d\nSAY end-%d' % (q, q, q)); r.has(id, 'end-%d' % q, 40); r.settled(id); time.sleep(.6)
def back(q): r.bus('sessions.revert', {'sessionId': id, 'userMessageId': mid(q)}); time.sleep(1.2)
def qs(): return [x for k, x in told(of_chat(r, id)) if k == 'U' and re.match(r'Q\d', x)] and [re.match(r'Q\d+', x).group(0) for k, x in told(of_chat(r, id)) if k == 'U']
try:
    r.start(); id = r.launch('codex', 'Q1 x\nTOOL echo m-1\nSAY end-1', transport=t); r.has(id, 'end-1', 40); r.settled(id); time.sleep(.6)
    turn(2); turn(3); back(3); turn(4); turn(5); back(5)
    f = rollouts(r); print(len(f), 'files', [(rows(x)[0]['payload'].get('history_base') or {}).get('end_byte_offset') for x in f]); before = qs()
    r.say(id, 'Q6 x\nTOOL echo m-6\nSLOW 9\nSAY ' + ' '.join('v%d' % i for i in range(40)) + ' end-6'); r.has(id, 'v5 ', 40); print('before', qs())
    r.kill(); away = f[nth] + '.away'
    if copies:
        for x in f:
            to = x.replace('/sessions/', '/archived_sessions/'); os.makedirs(os.path.dirname(to), exist_ok=True); shutil.copy(x, to)
    else: goes()
    if how == 'off':
        while 'task_complete' not in open(away if nth == 2 else f[2]).read().splitlines()[-1]: time.sleep(.3)
        time.sleep(.5); want_ = ('HOME=' + r.home).encode()
        for pid in filter(str.isdigit, os.listdir('/proc')):
            try:
                if want_ in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0') and int(pid) != r.fake.pid: os.kill(int(pid), 9)
            except OSError: pass
        r.start(); steady(r, id); print('opened', qs()); time.sleep(1); r.restart(); steady(r, id); print('opened again', qs())
        comes(); time.sleep(1); now = steady(r, id) and qs(); print('all files there', now); r.restart(); steady(r, id); now = qs(); print('and once more', now)
        check('off ' + ' '.join(sys.argv[2:]) + ': nothing is lost', '' if now == ['Q1', 'Q2', 'Q4', 'Q6'] else '      has %s' % now); panics(r); sys.exit()
    r.start(); time.sleep(2); print('joined', qs())
    if how == 'moment' and not copies: comes()
    r.has(id, 'end-6', 40); r.settled(id); time.sleep(1); print('turn over', qs(), r.row(id).get('mode')); began = time.time(); print('sent', r.http('POST', '/sessions/%s/message' % id, {'text': 'Q7 x\nTOOL echo m-7\nSAY end-7'}, timeout=30), '%.0f s' % (time.time() - began)); r.has(id, 'end-7', 15); print('mode', r.row(id).get('mode'), r.chat(id)[-2:] if not r.has(id, 'end-7', 1) else ''); last = qs(); print('a turn more', last)
    comes()
    r.end(id); time.sleep(1); now = qs(); print('stopped, all files there', now)
    want = ['Q1', 'Q2', 'Q4', 'Q6', 'Q7']; check('%s: nothing is lost' % ' '.join(sys.argv[1:]), '' if now == want else '      has %s, should %s' % (now, want)); panics(r)
    r.anew(); steady(r, id); print('import', qs()); print('%d bad' % len(bad))
finally: r.close()
