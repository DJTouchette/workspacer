#!/usr/bin/env python3
"""Which calls of Codex 0.180 are only in its rollout: a session that was never interrupted, its chat live and
imported from the file."""
from cody_lib import *
r = CodyRig('fileonly')
calls = ['CALL view_image {"path": "/nope.png"}', 'CALL exec_command {"cmd": 7}', 'CALL write_stdin {"session_id": 99, "chars": "x"}', 'CALL no_such_tool {"a": 1}', 'CALL list_mcp_resources {}', 'CALL get_goal {}',
         'CALL list_agent_models {}', 'CALL wait_agent {"ids": ["nobody"]}', 'CALL send_input {"id": "nobody", "message": "x"}', 'CALL read_file {"path": "/nope"}', 'CALL list_agents {}', 'CALL create_goal {"objective": "x"}',
         'CALL exec_command ' + json.dumps({'cmd': "apply_patch <<'EOF'\n*** Begin Patch\n*** Update File: nope.txt\n@@\n-a\n+b\n*** End Patch\nEOF\n"}), 'CALL exec_command {"cmd": "exit 3"}', 'CALL exec_command {"cmd": "echo x", "workdir": "/nowhere"}']
def seen(id): return [(i['name'], json.dumps(i['input'])[:70]) for i in whole(r, id) if i['kind'] == 'tool_use']
try:
    r.start(); id = r.launch('codex', 'Q1 a\n' + '\n'.join(calls) + '\nSAY end-1'); r.has(id, 'end-1', 90); r.settled(id); time.sleep(1); live = seen(id)
    r.end(id); r.anew(); late = seen(id); print(len(calls), 'calls;', len(live), 'live,', len(late), 'imported')
    for x in late: print('     %s %s' % ('both     ' if x in live else 'FILE ONLY', x))
    for x in live:
        if x not in late: print('     live only', x)
finally: r.close()
