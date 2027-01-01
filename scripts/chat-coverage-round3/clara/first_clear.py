#!/usr/bin/env python3
"""/clear as the very first thing in a fresh Claude, then turns, a kill, a
stop, a resume: is the chat there?   first_clear.py stream|pty"""
from clib import *
t = sys.argv[1]; rig = CRig('clara-firstclear-%s-%s' % (t, BUILD))
try:
    rig.start(); s = S(rig, 'aa', t); s.id = rig.launch('claude', None, transport=t); rig.settled(s.id); time.sleep(1)
    s.clear(); w, text = s.prompt(); rig.say(s.id, text); s.mem = ['ask-' + w, 'said-' + w]; s.chat = list(s.mem)
    print('the agent answered', bool(until(lambda: any(r['answer'].get('text') == 'said-' + w for r in rig.requests()), 20))); rig.settled(s.id); time.sleep(3)
    print('files', rig.files(), 'row', rig.rowdb(s.id)); s.right('running'); s.turn(); s.right('a second turn'); rig.restart(); time.sleep(2); s.right('engine killed and up, agent running'); s.turn(); s.right('a third')
    s.end(); s.right('stopped'); s.resume(); s.right('resumed'); s.end(); s.right('stopped again'); rig.restart(hard=False); s.right('restarted')
    time.sleep(12); print(rig.http('GET', '/chats/import'), rig.http('GET', '/sessions/%s/conversation' % s.id)); rig.restart(); time.sleep(12); s.right('12 s after another start'); print(rig.http('GET', '/chats/import'))
finally: done(rig)
