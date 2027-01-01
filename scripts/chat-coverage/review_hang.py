#!/usr/bin/env python3
"""The real OpenCode hangs (SIGSTOP) when the engine comes back: messages are in
the chat at once, sent once and in order, and a stop works.
  review_hang.py idle|midturn|stop|sendstop"""
from review_lib import *

what = sys.argv[1]; rig = ReviewRig('review-hang-' + what)


def server(): return [p for p in rig.pids('serve') if b'opencode' in open('/proc/%d/cmdline' % p, 'rb').read() and b'workspacer' not in open('/proc/%d/cmdline' % p, 'rb').read() and b'wks-shim' not in open('/proc/%d/cmdline' % p, 'rb').read()]
def halt(sig):
    for p in server(): os.kill(p, sig)
def asked(word): return sum(word in str(t) for k, t in rig.chat(id) if k == 'user_message')


rig.start()
try:
    id = rig.launch('opencode', 'SAY first-word'); print('first', rig.has(id, 'first-word', 110)); rig.settled(id); time.sleep(2)
    print('servers', server())
    if what != 'idle':
        rig.say(id, 'SLOW 14\nSAY ' + ' '.join('w%d' % n for n in range(60))); rig.has(id, 'w6', 30)
    rig.kill(); time.sleep(1); halt(signal.SIGSTOP); began = time.time(); rig.start()
    print('engine up after %.1f s' % (time.time() - began)); check('up within 10 s', time.time() - began < 10)
    if what in ('idle', 'midturn', 'sendstop'):
        for n in range(3):
            t = time.time(); r = rig.say(id, 'SAY answer-%d' % n); said = time.time() - t
            ok, took = until(lambda: asked('SAY answer-%d' % n), 15); check('message %d is in the chat at once' % n, ok and took < 1.5, 'send %.2f s, shown after %.2f s, %s' % (said, took, r))
    if what in ('stop', 'sendstop'):
        t = time.time(); rig.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'}); print('interrupt took %.2f' % (time.time() - t), rig.row(id).get('mode'), rig.turn_end(id))
    if what == 'stop':
        t = time.time(); ok = rig.end(id, 30); check('ending it works within seconds', ok and time.time() - t < 8, '%.1f s' % (time.time() - t))
        gone, took = until(lambda: not server(), 20); check('its server is gone', gone, '%s s %s' % (took, server())); halt(signal.SIGCONT)
    else:
        time.sleep(4); halt(signal.SIGCONT); t = time.time()
        if what == 'sendstop': time.sleep(12); print('after the stop:', rig.row(id).get('mode'), rig.turn_end(id), [r['answer'].get('text') for r in rig.requests()][-4:])
        else:
            ok, took = until(lambda: rig.has(id, 'answer-2', 1), 60); check('all are answered', ok, took); rig.settled(id); time.sleep(1)
            sent = [sum('answer-%d' % n in t for r, t in rig.requests()[-1]['turns'] if r == 'user') for n in range(3)]; check('each went to the model once', sent == [1, 1, 1], sent)
        check('each is in the chat once', [asked('SAY answer-%d' % n) for n in range(3)] == [1, 1, 1], [asked('SAY answer-%d' % n) for n in range(3)])
        chat = rig.chat(id); print('chat', [(k, str(t)[-60:]) for k, t in chat])
        if what == 'midturn':
            first = next((i for i, (k, t) in enumerate(chat) if 'SAY answer-0' in str(t)), 99); last = max((i for i, (k, t) in enumerate(chat) if 'w59' in str(t) and k == 'assistant_text'), default=-1)
            check('the cut answer is whole', last >= 0 and sum('w59' in str(t) for k, t in chat if k == 'assistant_text') == 1, last); check('the cut answer stands before the later messages', last < first, 'answer at %d, message at %d' % (last, first))
        rig.restart(); rig.settled(id); again = rig.chat(id); check('the same after another restart', again == chat, [(k, str(t)[-40:]) for k, t in again])
finally:
    halt(signal.SIGCONT); rig.close()
print('%s: %d failed' % (what, len(FAILS)))
