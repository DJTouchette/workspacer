#!/usr/bin/env python3
"""One session through a day: calls, a message into a running turn, an interrupt
in an answer and in a call, kill -9 and a clean restart in a turn, stop, start,
resume. Everything said is there once, in order, and the row is at rest after
each step.   day.py <provider> [pty]"""
import sys; sys.path.insert(0, '/home/user/rev/cov/scripts/chat-coverage')
from rig import *
import glob
signal.signal(signal.SIGTERM, lambda *_: sys.exit(1))
provider = sys.argv[1]; PTY = 'pty' in sys.argv; more = {'transport': 'pty'} if PTY else {'instructions': 'Be brief.'} if 'rpc' in sys.argv else {}; bad = []; KEPT = '/home/user/rev/roots/others-oc-plugin'


class R(Rig):
    def settle_in(self, config):
        super().settle_in(config)
        if os.path.isdir(KEPT): shutil.copytree(KEPT, self.home + '/.config/opencode', dirs_exist_ok=True)


def check(ok, what, seen=''):
    print('%-4s %s%s' % ('ok' if ok else 'FAIL', what, '' if ok else ' | ' + str(seen)[:1400]), flush=True); bad.extend([] if ok else [what])


rig = R('day')
def chat(): return [(k, ' '.join(str(t).split())) for k, t in rig.chat(id) if k in ('user_message', 'assistant_text', 'tool_use', 'tool_result')]
def rest(what, wait=60): time.sleep(0.7); rig.settled(id, wait); m = rig.row(id).get('mode'); check(m in ('input', 'idle'), 'at rest: ' + what, m)
def saw(w, kind='assistant', wait=60): r = rig.has(id, w, wait, kind); check(r, 'said: ' + w, chat()[-5:]); return r
def running_call(n):
    end = time.time() + 30
    while time.time() < end and sum(k == 'tool_use' for k, _ in chat()) < n: time.sleep(0.05)
def calls(): return sum(k == 'tool_use' for k, _ in chat())
long = lambda n: 'SLOW 6\nSAY ' + ' '.join('w%d' % i for i in range(30)) + ' end-%d' % n
try:
    rig.start(); id = rig.launch(provider, 'q-1\nTOOL echo $((1000+1))-ran\nTOOL echo $((1000+2))-ran\nSAY end-1', **more); saw('end-1', wait=150); rest('first turn')
    c = calls(); rig.say(id, 'q-2\nTOOL sleep 4; echo $((1000+3))-ran\nSAY end-2'); running_call(c + 1); time.sleep(0.5); rig.say(id, 'q-3 meanwhile\nSAY end-3'); saw('end-3'); rest('a message into a turn')
    if provider == 'claude' and PTY:     # an interrupted terminal stays at responding, on main too
        for n in (4, 5, 6): rig.say(id, 'q-%d\nSAY end-%d' % (n, n)); saw('end-%d' % n); rest('a plain turn')
    else:
        rig.say(id, 'q-4\n' + long(4)); time.sleep(3.5); print('   interrupt', str(rig.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'}))[:60]); rest('interrupted in an answer', 20)
        rig.say(id, 'q-5\nSAY end-5'); saw('end-5'); rest('after it')
        c = calls(); rig.say(id, 'q-6\nTOOL sleep 20; echo never\nSAY never'); running_call(c + 1); time.sleep(1); rig.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'}); rest('interrupted in a call', 15)
    rig.say(id, 'q-7\nTOOL echo $((1000+7))-ran\n' + long(7)); time.sleep(4); rig.kill(); time.sleep(1); rig.start(); saw('end-7'); rest('killed in an answer')
    c = calls(); rig.say(id, 'q-8\nTOOL sleep 3; echo $((1000+8))-ran\nSAY end-8'); running_call(c + 1); rig.kill(); time.sleep(5); rig.start(); saw('end-8'); rest('ended while away')
    live = chat(); rig.end(id); time.sleep(1); check(chat() == live, 'stopped: the same', '%s\n   live %s' % (chat(), live)); check(rig.row(id).get('mode') == 'stopped', 'stopped', rig.row(id).get('mode'))
    rig.restart(hard=False); check(chat() == live, 'a new engine: the same', chat()); rig.launch(provider, 'q-9\nSAY end-9', resume=id, **more); saw('end-9'); rest('resumed')
    rig.say(id, 'q-10\n' + long(10)); time.sleep(3); rig.stop(); rig.start(); time.sleep(8)
    if rig.row(id).get('mode') == 'stopped': rig.launch(provider, 'q-11\nSAY end-11', resume=id, **more)
    else: rig.settled(id); rig.say(id, 'q-11\nSAY end-11')
    saw('end-11'); rest('a clean restart in an answer, gone on'); rig.end(id); time.sleep(1); rig.restart(); got = chat(); print('   ' + ' / '.join('%s:%s' % (k.split('_')[-1][:6], t[:22]) for k, t in got))
    text = [t for _, t in got]; n = {q: sum(__import__('re').search(r'q-%d\b' % q, t) is not None for k, t in got if k == 'user_message') for q in range(1, 12)}; check(set(n.values()) == {1}, 'each message once', n)
    for w in ['%d-ran' % (1000 + i) for i in (1, 2, 3, 7, 8)]: check(sum(w in t for k, t in got if k == 'tool_result') == 1, 'result once: ' + w)
    ends = [e for k, t in got if k == 'assistant_text' for e in __import__('re').findall(r'end-(\d+)', t) if e not in ('10', '4', '6')]; check(ends in (['1', '2', '3', '5', '7', '8', '9', '11'], ['1', '3', '5', '7', '8', '9', '11']), 'answers once, in order', ends)
    whole = [t for k, t in got if k == 'assistant_text' and 'end-7' in t]; check(whole == [' '.join('w%d' % i for i in range(30)) + ' end-7'], 'the answer over the kill is one', whole)
    if provider in ('claude', 'codex'):
        rig.stop(); [os.remove(p) for p in glob.glob(rig.root + '/data/chats.db*')]; rig.start(); time.sleep(0.5); new = chat(); print('ok  ' if new == got else 'DIFF', 'as an import', '' if new == got else '\n   only saved %s\n   only import %s' % ([x for x in got if x not in new], [x for x in new if x not in got]))
finally:
    rig.close(); check('panicked' not in open(rig.root + '/serve.log').read(), 'no panic'); print('== %s day %s: %s' % (os.path.basename(BIN), sys.argv[1:], 'all held' if not bad else '%d FAILED %s' % (len(bad), bad)))
