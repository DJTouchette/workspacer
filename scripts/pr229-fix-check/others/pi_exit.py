#!/usr/bin/env python3
"""Pi without a terminal (the repo's stand-in) is ended in its answer: how soon
does the session stop, is its text there once and in order, does a resume at
once work, and a restart of the engine at that moment?   COV_STANDIN=1
   pi_exit.py agent|user [none|sleeps|prints|floods] [now|stop|kill] [late]
agent: kill -9 of Pi; user: the session is stopped. A child that Pi started
holds its stdout: silent, a line each second, or as fast as it can. now: resumed
at once; stop, kill: the engine is stopped or killed right behind it."""
import sys; sys.path.insert(0, '/home/user/rev/cov/scripts/chat-coverage')
from rig import *
import re, threading
signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
how, child, then = (sys.argv[1:] + ['none', 'now'])[:3] if len(sys.argv) > 2 else (sys.argv[1], 'none', 'now'); bad = []
then = sys.argv[3] if len(sys.argv) > 3 else 'now'
CHILD = {'sleeps': 'sleep 45', 'prints': 'for i in $(seq 45); do echo noise $i; sleep 1; done', 'floods': 'timeout 45 yes noise'}


def check(ok, what, seen=''):
    print('%-4s %s%s' % ('ok' if ok else 'FAIL', what, '' if ok else ' | ' + str(seen)[:700]), flush=True); bad.extend([] if ok else [what])


rig = Rig('pi-exit'); p = rig.root + '/bin/pi'; s = open(p).read(); a = "            line({'type': 'agent_start'})\n"; assert a in s
if child != 'none': s = s.replace(a, a + "            if turn == 2: __import__('subprocess').Popen(['sh', '-c', %r])\n" % CHILD[child])
open(p, 'w').write(s.replace('time.sleep(0.01)', 'time.sleep(0.05)'))
def pis():
    """The Pis of this rig alone: others run the same program next to it."""
    out = []
    for q in filter(str.isdigit, os.listdir('/proc')):
        try: ours = ('HOME=' + rig.home).encode() in open('/proc/%s/environ' % q, 'rb').read().split(b'\0')
        except OSError: continue
        c = rd(q).split(b'\0')
        if ours and b'python' in c[0] and len(c) > 1 and c[1].endswith(b'/bin/pi'): out.append(int(q))
    return out
def rd(q):
    try: return open('/proc/%s/cmdline' % q, 'rb').read()
    except OSError: return b''
def texts(): return [' '.join(t.split()) for k, t in rig.chat(id) if k == 'assistant_text']
def orderly(t): w = re.findall(r't\d+-[ab]\d+', t); return bool(w) and w == ['%s%d' % (re.match(r't\d+-[ab]', w[0])[0], i + 1) for i in range(len(w))]
def mode(): return rig.row(id).get('mode')
try:
    rig.start(); id = rig.launch('pi', 'one', instructions='Be brief.'); check(rig.has(id, 't1-b40', 40), 'first turn'); rig.settled(id); rig.say(id, 'two'); rig.has(id, 't2-a15', 20); mine = pis(); t = time.time()
    if how == 'agent': check(len(mine) == 1, 'one Pi', mine); [os.kill(q, 9) for q in mine]
    else: threading.Thread(target=lambda: rig.http('POST', '/sessions/%s/signal' % id, {'signal': 'SIGTERM'}), daemon=True).start()
    if then == 'now':
        while mode() != 'stopped' and time.time() < t + 60: time.sleep(0.02)
        d = time.time() - t; print('   stopped after %.1f s' % d); check(d < 6, 'stops soon', '%.1f s' % d)
    else:
        time.sleep(0.3); b = time.time()
        if then == 'stop':
            try: rig.stop(40); print('   the engine stopped in %.1f s' % (time.time() - b)); check(time.time() - b < 15, 'the engine stops soon', time.time() - b)
            except subprocess.TimeoutExpired: check(False, 'the engine stops', 'not in 40 s'); rig.kill()
        else: rig.kill()
        rig.start(); b = time.time()
        while mode() != 'stopped' and time.time() < b + 60: time.sleep(0.05)
        print('   stopped %.1f s after the new start' % (time.time() - b)); check(mode() == 'stopped', 'stops', mode())
    was = texts(); two = [x for x in was if x.startswith('t2')]; print('   the cut answer: %s' % [(x[:5], x[-7:]) for x in two]); check(len(two) == 1 and orderly(two[0]) and int(re.findall(r'a(\d+)', two[0])[-1]) >= 15, 'the cut answer is there once, in order', two)
    b = time.time(); r = None
    for n in range(3):
        try: rig.launch('pi', 'three', resume=id, instructions='Be brief.'); break
        except Refused as e: r = e; time.sleep(0.5)
    print('   resume took %.1f s %s' % (time.time() - b, r or '')); check(rig.has(id, 't3-b40', 30), 'resumed: answers', rig.chat(id)[-3:]); rig.settled(id, 10); check(mode() in ('input', 'idle'), 'at rest', mode())
    now = texts(); check(now[:len(was)] == was and all(sum(x.startswith(h) for x in now) == 1 for h in ('t1-a', 't1-b', 't2-a', 't3-a', 't3-b')) and all(orderly(x) for x in now if x.startswith('t')), 'all once and in order', [(x[:6], x[-8:]) for x in now]); users = [t for k, t in rig.chat(id) if k == 'user_message']; check(users == ['one', 'two', 'three'], 'the messages', users)
    if 'late' in sys.argv:     # until what the first Pi left running has ended too
        time.sleep(50); check(mode() in ('input', 'idle'), 'later: at rest', mode()); check(texts() == now, 'later: the same', texts()); rig.say(id, 'four'); check(rig.has(id, 't4-b40', 30), 'later: answers', rig.chat(id)[-2:]); rig.settled(id, 10); check(mode() in ('input', 'idle'), 'later: at rest again', mode()); now = texts(); check(sum(x.startswith('t4') for x in now) == 2, 'later: once', now[-3:])
    rig.end(id); rig.restart(); check(texts() == now, 'a new engine: the same', texts())
finally:
    rig.close(); check('panicked' not in open(rig.root + '/serve.log').read(), 'no panic'); subprocess.run(['true']); print('== %s pi_exit %s: %s' % (os.path.basename(BIN), ' '.join(sys.argv[1:]), 'all held' if not bad else '%d FAILED %s' % (len(bad), bad)))
