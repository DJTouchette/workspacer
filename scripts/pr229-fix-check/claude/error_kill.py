#!/usr/bin/env python3
"""Claude in the app: a turn fails (API error 400). Once the chat shows the error, the engine
and the agent are killed (kill -9) after 0 to 0.3 s, and the engine starts again. Claude's file
has the error. Does the chat, then, after a resume with a turn, and after a stop and a restart?
   error_kill.py stream|pty [rounds] [alive]"""
from clib_here import *
t = sys.argv[1]; n = int((sys.argv[2:] or ['8'])[0]); alive = 'alive' in sys.argv; rig = CRig('errkill-%s-%s' % (t, BUILD)); rows = []
def dead(s):
    for p in filter(str.isdigit, os.listdir('/proc')):
        try:
            a = open('/proc/%s/cmdline' % p, 'rb').read(); e = open('/proc/%s/environ' % p, 'rb').read()
            if s.id.encode() in a and ('HOME=' + rig.home).encode() in e: os.kill(int(p), 9)
        except OSError: pass
def infile(s): return sum('API Error' in l and '"<synthetic>"' in l for f in glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % s.id) for l in open(f))
def seq(s): return ['ERR' if k == 'error' or 'API Error' in str(x) else w for k, x in rig.chat(s.id) for w in ([0] if k == 'error' or 'API Error' in str(x) else words(k, str(x)))]
try:
    rig.start()
    for i in range(n):
        s = S(rig, 'a%d' % i, t).begin(); gap = [0, .05, .15, .3][i % 4]; rig.settled(s.id); rig.say(s.id, 'FAIL 400'); until(lambda: s.errs(), 20, .01); time.sleep(gap); rig.kill()
        if not alive: dead(s)
        rig.start(); time.sleep(4); there = infile(s); a = seq(s)
        if rig.row(s.id).get('mode') != 'stopped': s.end()
        s.mem = [None]; s.resume(); b = seq(s); s.end(); rig.restart(hard=False); time.sleep(1); c = seq(s); want = s.chat[:2] + ['ERR'] + s.chat[2:]
        say_(not there or a == want[:3] and b == c == want, 'round %d, %.2f s, errors in the file %d' % (i, gap, there), 'then %s, resumed %s, restarted %s' % (a, b, c))
finally: done(rig)
