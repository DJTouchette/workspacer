#!/usr/bin/env python3
"""K1 once more, for a turn with a call that only Codex's file has (a picture
that is not there, an edit refused by the sandbox): the engine is killed in the
middle of the answer. Is the answer one item, and the call before it?
   pr3_split_reply.py [stream|pty]"""
import sys
from agents_lib import *
transport = (sys.argv[1:] or ['stream'])[0]
rig = AgentsRig('pr3-split-' + transport); SAID = ' '.join('v%d' % n for n in range(20)) + ' end-rook'
CALLS = {'nothing special': 'TOOL echo ok', 'a picture that is not there': 'CALL view_image {"path": "/nope.png"}',
         'a refused edit': 'CALL exec_command ' + json.dumps({'cmd': "apply_patch <<'EOF'\n*** Begin Patch\n*** Add File: /etc/zzz.txt\n+hello\n*** End Patch\nEOF\n"}),
         'a refused escalation': 'CALL exec_command ' + json.dumps({'cmd': 'touch /root/x', 'sandbox_permissions': 'require_escalated', 'justification': 'j'})}


def look(what, when):
    chat = rig.chat(id); said = [t for k, t in chat if k == 'assistant_text' and ('v1 ' in str(t) or 'end-rook' in str(t))]
    last = rig.mcp_call('get_conversation', {'sessionId': id, 'lastMessage': True})[1]; cli = rig.cli('logs', id, '--last').stdout
    ok = said == [SAID] and SAID in last and SAID in cli
    print('%-4s %-7s %-28s %-9s in %d items; lastMessage whole %s, logs --last whole %s | %s' % ('ok' if ok else 'FAIL', transport, what, when, len(said), SAID in last, SAID in cli, [(k, str(t)[:16]) for k, t in chat[2:]]), flush=True)


try:
    rig.start()
    for what, call in list(CALLS.items())[:4 if transport == 'stream' else 2]:
        id = rig.launch('codex', 'SLOW 1\nSAY zero', transport=transport, **(dict(skipPermissions=False, permissionMode='workspace') if transport == 'stream' else {})); rig.has(id, 'zero'); rig.settled(id, 20)
        rig.say(id, '%s\nSLOW 8\nSAY %s' % (call, SAID)); rig.has(id, 'v5', 30); rig.restart()
        rig.has(id, 'end-rook', 30); rig.settled(id, 20); look(what, 'running'); rig.end(id); time.sleep(1); look(what, 'stopped')
finally: rig.close()
