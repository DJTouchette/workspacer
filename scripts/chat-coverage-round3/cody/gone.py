#!/usr/bin/env python3
"""A fork whose original's file, or whose own file, is gone: what the chat has, and what resume, a message, a fork and
an undo say. Nothing may be lost from the chat and nobody may go on without the history unsaid.   gone.py <stream|pty>"""
from cody_lib import *
t = sys.argv[1]; r = CodyRig('gone-' + t)
ask = lambda n: 'Q%d x\nTOOL echo m-%d\nSAY end-%d' % (n, n, n)
def q(id): return [int(x) for k, y in told(of_chat(r, id)) if k == 'U' for x in re.findall(r'Q(\d+) x', y)]
def turn(id, n): r.say(id, ask(n)); ok = r.has(id, 'end-%d' % n, 20); r.settled(id, 20); return ok
def tried(f):
    try: return f()
    except Exception as e: return 'REFUSED ' + str(e)[:400]
def tail(id): return [(k, x[-160:]) for k, x in of_chat(r, id)][-3:]
def memory(n):
    for x in reversed(r.requests()):
        u = [int(m) for role, y in x['turns'] if role == 'user' for m in re.findall(r'Q(\d+) x', y)]
        if n in u: return u
try:
    r.start(); o = r.launch('codex', ask(1), transport=t); r.has(o, 'end-1', 40); r.settled(o); turn(o, 2)
    f = r.bus('launch.fork', {'sessionId': o})['sessionId']; r.settled(f); time.sleep(1); turn(f, 3); g = r.bus('launch.fork', {'sessionId': f})['sessionId']; r.settled(g); time.sleep(1); turn(g, 4)
    for x in (o, f, g): r.end(x)
    time.sleep(1); files = rollouts(r); print([(os.path.basename(p)[28:], os.path.getsize(p)) for p in files]); os.rename(files[0], r.root + '/o.jsonl'); r.restart()
    for x, want in ((o, [1, 2]), (f, [1, 2, 3]), (g, [1, 2, 3, 4])): check('%s the original gone: chat %s' % (t, want), '' if q(x) == want else '      %s' % q(x))
    print('  resume fork:', tried(lambda: r.launch('codex', None, resume=f, transport=t) and 'started')); time.sleep(3); print('   ', r.row(f).get('mode'), tail(f)); said = tried(lambda: turn(f, 5)); print('  message:', said, tail(f), 'memory', memory(5))
    check('%s nobody goes on without the history, unsaid' % t, '' if memory(5) in (None, [1, 2, 3, 5]) else '      the model had %s' % memory(5))
    print('  fork of it:', str(tried(lambda: r.bus('launch.fork', {'sessionId': g})))[:300])
    r.stop(); os.rename(r.root + '/o.jsonl', files[0]); r.start(); time.sleep(1)
    print('  the file is back; resume:', str(tried(lambda: r.launch('codex', None, resume=f, transport=t)))[:200]); time.sleep(2); said = tried(lambda: turn(f, 6)); print('  message', said, tail(f), 'memory', memory(6))
    for p in rollouts(r): os.remove(p)
    r.end(f); r.restart(); print('  all files gone', [q(x) for x in (o, f, g)])
    for x, want in ((o, [1, 2]), (g, [1, 2, 3, 4])): check('%s all gone: chat %s' % (t, want), '' if q(x) == want else '      %s' % q(x))
    x = tried(lambda: r.launch('codex', ask(7), resume=g, transport=t)); print('  resume with a message:', str(x)[:200]); time.sleep(5); print('   ', r.row(g).get('mode'), tail(g), 'memory', memory(7))
    check('%s nobody goes on without the history, unsaid (2)' % t, '' if memory(7) in (None, [1, 2, 3, 4, 7]) else '      the model had %s' % memory(7)); print('  fork:', str(tried(lambda: r.bus('launch.fork', {'sessionId': o})))[:400]); print('%d bad' % len(bad))
finally: r.close()
