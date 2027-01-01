#!/usr/bin/env python3
"""What the row says at the first answer after an engine restart, and whether it is right and does not stick: Codex in
a turn, done meanwhile, at rest, dead; and a message sent at that very moment: once in the chat, once at the model.
   state.py <stream|pty> [rounds=3]"""
from cody_lib import *
t, rounds = sys.argv[1], int((sys.argv[2:] or [3])[0]); r = CodyRig('state-' + t); q = [1]
def nxt(): q[0] += 1; return q[0]
def mode(): return r.row(id).get('mode')
def once(n, when):
    r.has(id, 'end-%d' % n, 30); r.settled(id, 20); time.sleep(.4)
    a = sum(1 for k, x in told(of_chat(r, id)) if k == 'U' and x.startswith('Q%d ' % n)); b = sum(1 for k, x in told(of_chat(r, id)) if k == 'A' and 'end-%d' % n in x)
    f = sum(1 for k, x in told(of_file(r, rollouts(r)[0])) if k == 'U' and x.startswith('Q%d ' % n))
    check('%s %s: in the chat once, for Codex once' % (t, when), '' if (a, b, f) == (1, 1, 1) else '      chat %d, answered %d, in its file %d; ends %s' % (a, b, f, [(k, x[-20:]) for k, x in of_chat(r, id)][-5:]))
    check('%s %s: back at its prompt' % (t, when), '' if mode() == 'input' else '      mode %s' % mode())
try:
    r.start(); id = r.launch('codex', 'Q1 a\nSAY end-1', transport=t); r.has(id, 'end-1', 40); r.settled(id)
    for k in range(rounds):
        n = nxt(); r.say(id, 'Q%d x\nTOOL echo m-%d\nSLOW 6\nSAY one two three four five six end-%d' % (n, n, n)); time.sleep(1.5); r.kill(); time.sleep(.3 * k); r.start(); m = mode(); check('%s at work: reads so at once' % t, '' if m == 'responding' else '      mode %s' % m)
        n2 = nxt(); r.say(id, 'Q%d x\nSAY end-%d' % (n2, n2)); once(n2, 'sent into the running turn at the start')
        n = nxt(); r.say(id, 'Q%d x\nSLOW 1\nSAY a b c end-%d' % (n, n)); time.sleep(.7); r.kill(); time.sleep(2.5); r.start(); m = mode(); check('%s done meanwhile: at its prompt at once' % t, '' if m == 'input' else '      mode %s' % m); once(n, 'done meanwhile')
        r.kill(); r.start(); m = mode(); check('%s at rest: at its prompt' % t, '' if m == 'input' else '      mode %s' % m); n = nxt(); r.say(id, 'Q%d x\nTOOL echo m-%d\nSAY end-%d' % (n, n, n)); once(n, 'sent at the start')
        n = nxt(); r.say(id, 'Q%d x\nWAIT 3\nSAY end-%d' % (n, n)); time.sleep(1); r.kill(); r.start(); r.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'}) if k == 9 else None; r.kill(); r.start(); m = mode(); check('%s at work, two kills in a row: reads so' % t, '' if m == 'responding' else '      mode %s' % m); once(n, 'two kills in a row')
    why, gone, left = compare(r, id); check('%s the whole chat' % t, why)
    n = nxt(); r.say(id, 'Q%d x\nTOOL echo m-%d\nSLOW 9\nSAY a b c end-%d' % (n, n, n)); time.sleep(1.5); r.kill()
    for pid in filter(str.isdigit, os.listdir('/proc')):
        try:
            if ('HOME=' + r.home).encode() in open('/proc/%s/environ' % pid, 'rb').read() and b'codex' in open('/proc/%s/cmdline' % pid, 'rb').read(): os.kill(int(pid), 9)
        except OSError: pass
    r.start(); time.sleep(1); m = mode(); check('%s Codex dead: not at work' % t, '' if m == 'stopped' else '      mode %s' % m)
    r.launch('codex', 'Q99 x\nSAY end-99', resume=id, transport=t); q[0] = 99; once(99, 'resumed after that'); why, gone, left = compare(r, id); check('%s the whole chat' % t, why); print('%d bad' % len(bad))
finally: r.close()
