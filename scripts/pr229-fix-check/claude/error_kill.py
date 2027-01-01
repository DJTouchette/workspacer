#!/usr/bin/env python3
"""Claude: a turn fails (API error 400). The engine and the agent are killed (kill -9) at the
moment the user's message is in chats.db and the error is not yet, while Claude's file has it
(a window of up to 0.2 s, when the message follows the answer before it at once). The engine starts again (`alive`: the agent
is left running). Does the chat have the error, then, after a
resume with a turn, and after a stop and a restart?   error_kill.py stream|pty [rounds] [alive]
Only rounds that hit the window count; `missed` are the others."""
from clib_here import *
t = sys.argv[1]; n = int((sys.argv[2:] or ['8'])[0]); rig = CRig('errkill-%s-%s' % (t, BUILD)); hit = 0
def dead(s):
    for p in filter(str.isdigit, os.listdir('/proc')):
        try:
            a = open('/proc/%s/cmdline' % p, 'rb').read(); e = open('/proc/%s/environ' % p, 'rb').read()
            if s.id.encode() in a and ('HOME=' + rig.home).encode() in e: os.kill(int(p), 9)
        except OSError: pass
def infile(s): return any('API Error' in l and '"<synthetic>"' in l for f in glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % s.id) for l in open(f))
def saved(s):
    c = sqlite3.connect('file:%s/data/chats.db?mode=ro' % rig.root, uri=True)
    try: return ['ERR' if 'API Error' in b else 'FAIL' if 'FAIL 400' in b else k for k, b in c.execute('select i.kind, i.body from items i join chats c on c.rowid=i.chat where c.session_id=? order by i.id', (s.id,))]
    finally: c.close()
def seq(s): return [x for k, y in rig.chat(s.id) for x in (['ERR'] if k == 'error' or 'API Error' in str(y) else words(k, str(y)))]
try:
    rig.start()
    for i in range(n):
        s = S(rig, 'a%d' % i, t); w, text = s.prompt(); s.id = rig.launch('claude', text, transport=t); s.chat = ['ask-' + w, 'said-' + w]
        # Right behind the first answer, so that the message is saved with that and the error is not.
        until(lambda: 'said-' + w in s.words() and rig.row(s.id).get('mode') == 'input', 20, .01); time.sleep(.01 * i); rig.say(s.id, 'FAIL 400'); end = time.time() + 5; in_window = False
        while time.time() < end and not in_window:
            have = saved(s)
            if 'ERR' in have: break
            in_window = 'FAIL' in have and infile(s)
        if in_window: rig.serve.kill(); rig.kill(); 'alive' in sys.argv or dead(s); have = saved(s); in_window = 'ERR' not in have
        else: print('missed round %d' % i); s.end(); continue
        rig.start(); time.sleep(1.5); seq(s); time.sleep(4); a = seq(s)
        if not in_window: print('missed round %d' % i); continue
        hit += 1
        if rig.row(s.id).get('mode') != 'stopped': s.end()
        s.mem = [None]; s.resume(); b = seq(s); s.end(); rig.restart(hard=False); time.sleep(1); c = seq(s); want = s.chat[:2] + ['ERR'] + s.chat[2:]
        say_(a == want[:3] and b == c == want, 'round %d, saved when killed %s' % (i, have), 'then %s, resumed %s, restarted %s' % (a, b, c))
    print('rounds in the window: %d of %d' % (hit, n))
finally: done(rig)
