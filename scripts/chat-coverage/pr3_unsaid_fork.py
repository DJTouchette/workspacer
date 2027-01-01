#!/usr/bin/env python3
"""A fork nothing was said in yet: stopped or killed, then opened again and
talked to.   pr3_unsaid_fork.py claude|codex"""
import sys
from handoff_rig import *

provider = sys.argv[1]
rig = Rig('pr3-unsaid-' + provider); rig.who = provider


def ask(n): return 'ask-%d-mango\nSAY said-%d-kiwi' % (n, n)
def said(id): return [str(t).split('\n')[0] for k, t in rig.chat(id) if k in ('user_message', 'assistant_text')]
def want(*ns): return [w for n in ns for w in ('ask-%d-mango' % n, 'said-%d-kiwi' % n)]
def turn(id, n):
    at = len(rig.requests()); r = rig.tried(lambda: rig.say(id, ask(n))); ok = rig.check('a message is answered', lambda: (rig.has(id, 'said-%d-kiwi' % n, 25), [r, rig.chat(id)[-2:]])); rig.settled(id)
    if ok: rig.check('the agent has the old part', lambda: rig.heard(at, 'said-1-kiwi', 'ask-%d-' % n)); rig.check('chat', lambda: (said(id) == want(1, 2, n), said(id)))


rig.start()
try:
    id = rig.launch(provider, ask(1)); rig.has(id, 'said-1-kiwi'); rig.settled(id); rig.say(id, ask(2)); rig.has(id, 'said-2-kiwi'); rig.settled(id)
    def new(): f = rig.bus('launch.fork', {'sessionId': id})['sessionId']; rig.settled(f); time.sleep(2); return f
    def again(f): rig.resume(provider, f)
    def hub(f): rig.tell('message that resumes', rig.tried(lambda: rig.bus('sessions.sendMessage', {'sessionId': f, 'text': ask(4), 'resumePaused': True})))
    f = new(); rig.phase = 'ended, resumed'; rig.end(f); time.sleep(1); again(f); turn(f, 3)
    f = new(); rig.phase = 'killed+up'; rig.restart(); rig.settled(f); turn(f, 3)
    f = new(); rig.phase = 'killed, ended, resumed'; rig.restart(); rig.settled(f); rig.end(f); time.sleep(1); again(f); turn(f, 3)
    f = new(); rig.phase = 'ended, up, resumed'; rig.end(f); time.sleep(1); rig.restart(); again(f); turn(f, 3)
    f = new(); rig.phase = 'paused, resumed'; rig.stop(); rig.start(); time.sleep(2); rig.tell('mode', rig.row(f).get('mode')); again(f); turn(f, 3)
    f = new(); rig.phase = 'message to paused'; rig.stop(); rig.start(); time.sleep(2); hub(f); rig.check('answered', lambda: (rig.has(f, 'said-4-kiwi', 25), rig.chat(f)[-2:]))
finally: rig.close()
