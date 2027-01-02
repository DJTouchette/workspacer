#!/usr/bin/env python3
"""C. A message that was answered with 200, and the engine is killed (-9) 0, 5, 20 or 50 ms after that answer: is it in the chat after the
start, once, and did it reach the agent or does it still wait to go?   durable.py claude-pty|claude|codex|codex-pty|pi|opencode [rounds of 4] [busy]
busy: the message is sent into a working turn."""
from lib import *
import collections, http.client
kind = sys.argv[1]; provider, t = (kind.split('-') + [None])[:2]; rounds = int((sys.argv[2:] or ['5'])[0]); inturn = 'busy' in sys.argv
rig = ERig('durable-%s%s' % (kind, '-busy' * inturn)); tally = collections.Counter()
def post(id, text):
    """(status, body, when the whole answer was here), on a connection that is open already."""
    c = http.client.HTTPConnection('127.0.0.1', rig.api, timeout=60); c.connect(); c.request('POST', '/sessions/%s/message' % id, json.dumps({'text': text}), {'Content-Type': 'application/json'}); r = c.getresponse(); b = r.read(); at = time.time(); return r.status, b.decode()[:200], at
def reached(w): return sum(any('ask-' + w in x for role, x in r['turns'][-4:] if role == 'user') for r in rig.requests())
def shown(w): return sum('ask-' + w in str(x) for k, x in rig.chat(id) if 'user' in k)
try:
    rig.start(); n = 0; id = rig.launch(provider, 'ask-dd-00x\nSAY said-dd-00x', **({'transport': 'pty' if t else 'stream'} if provider in ('claude', 'codex') else {})); rig.has(id, 'said-dd-00x', 90); rig.settled(id)
    for r in range(rounds):
        for gap in (0, 5, 20, 50):
            n += 1; w = 'dd-%02dx' % n; time.sleep(1)
            if inturn: rig.say(id, 'ask-dt-%02dx\nWAIT 6\nSAY said-dt-%02dx' % (n, n)); time.sleep(2)
            st, body, at = post(id, 'ask-%s\nSAY said-%s' % (w, w)); wait = at + gap / 1000 - time.time(); wait > 0 and time.sleep(wait); rig.kill(); late = (time.time() - at) * 1000
            if st != 200: print('not 200:', st, body); tally['not 200'] += 1
            time.sleep(1); rig.start(); first = until(lambda: shown(w) > 0, 4) is True; mode = rig.row(id).get('mode'); got = until(lambda: reached(w) > 0, 15) is True; extra = ''
            if not got:
                if rig.row(id).get('mode') in ('stopped', None): extra = 'stopped; resumed'; rig.launch(provider, None if provider == 'claude' else 'ask-dr-%02dx\nSAY said-dr-%02dx' % (n, n), resume=id, **({'transport': 'pty' if t else 'stream'} if provider in ('claude', 'codex') else {}))
                else: extra = 'next message'; rig.say(id, 'ask-dr-%02dx\nSAY said-dr-%02dx' % (n, n))
                got = 'later' if until(lambda: reached(w) > 0, 15) is True else False
            time.sleep(1); k = shown(w); what = '%s, %s' % ({0: 'NOT in the chat', 1: 'in the chat once'}.get(k, 'in the chat %d times' % k), {True: 'reached the agent', 'later': 'waited, went with the next', False: 'never reached the agent'}[got])
            good = k == 1 and got; tally[(gap, what)] += st == 200; print('%-4s %2d ms (killed %.1f ms after) %s: %s %s %s' % ('ok' if good else 'FAIL', gap, late, w, what, mode, extra), '' if good else body, flush=True)
            if not good: FAILS.append('%d ms: %s' % (gap, what))
            if rig.row(id).get('mode') in ('stopped', None): rig.launch(provider, 'ask-dq-%02dx\nSAY said-dq-%02dx' % (n, n), resume=id, **({'transport': 'pty' if t else 'stream'} if provider in ('claude', 'codex') else {}))
            until(lambda: rig.row(id).get('mode') == 'input', 40)
    for k, v in sorted(tally.items(), key=str): print('  ', k, v)
    if sum(tally.values()) < rounds * 4: FAILS.append('only %d tries of %d' % (sum(tally.values()), rounds * 4))
finally: finish(rig, kind + ' busy' * inturn)
