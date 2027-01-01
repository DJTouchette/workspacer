#!/usr/bin/env python3
"""After /clear Claude has another conversation. What do a fork, a fork at a
message before and after the /clear, and a resume of it have: running, after an
engine restart, stopped?   pr3_after_clear.py [stream|pty]"""
import sys
from handoff_rig import *

transport = (sys.argv[1:] or ['stream'])[0]
rig = Rig('pr3-after-clear-' + transport); rig.who = 'claude'


def ask(n): return 'ask-%d-mango\nSAY said-%d-kiwi' % (n, n)
def mid(id, n): i = next(i for i in rig.items(id) if i['kind'] == 'user_message' and i['text'].startswith('ask-%d-' % n)); return i.get('uuid') or i.get('message_id')
def turn(id, n): rig.say(id, ask(n)); rig.check('turn %d' % n, lambda: (rig.has(id, 'said-%d-kiwi' % n, 40), rig.chat(id)[-3:])); rig.settled(id)


def fork(what, old, agent_has, agent_lacks, n, at=None):
    """Forked, then asked: what the agent was given, and what the chat shows."""
    r = rig.tried(lambda: rig.bus('launch.fork', {'sessionId': old, **({'atMessageId': mid(old, at)} if at else {})})); f = isinstance(r, dict) and r.get('sessionId')
    if not rig.check(what, lambda: (bool(f), r)): return
    rig.settled(f); time.sleep(1); since = len(rig.requests()); rig.say(f, ask(n))
    if not rig.check(what + ': answers', lambda: (rig.has(f, 'said-%d-kiwi' % n, 40), rig.chat(f)[-3:])): return
    given = json.dumps([q['turns'] for q in rig.requests(since) if 'ask-%d-' % n in json.dumps(q['turns'])][-1:])
    chat = json.dumps(rig.chat(f)); word = lambda k: 'said-%d-kiwi' % k
    rig.check(what + ': the agent has what it should', lambda: (all(word(k) in given for k in agent_has) and not any(word(k) in given for k in agent_lacks), [k for k in range(1, 9) if word(k) in given]))
    rig.check(what + ': the chat has that too', lambda: (all(word(k) in chat for k in agent_has), [k for k in range(1, 9) if word(k) in chat])); rig.end(f)


def all_forks(id, n):
    fork('fork', id, [3, 4], [1, 2], n)
    fork('fork at message 4', id, [3], [1, 2, 4], n + 1, 4)
    fork('fork at message 2, before /clear', id, [1], [2, 3, 4], n + 2, 2)


try:
    rig.start(); id = rig.launch('claude', ask(1), transport=transport); rig.has(id, 'said-1-kiwi'); rig.settled(id)
    turn(id, 2); rig.say(id, '/clear'); time.sleep(4); rig.settled(id); turn(id, 3); turn(id, 4)
    rig.phase = 'running'; all_forks(id, 10)
    rig.restart(); rig.settled(id); rig.phase = 'killed+up'; all_forks(id, 20)
    rig.end(id); time.sleep(1); rig.phase = 'stopped'; all_forks(id, 30)
    rig.restart(); rig.phase = 'stopped+up'; all_forks(id, 40)
finally: rig.close()
