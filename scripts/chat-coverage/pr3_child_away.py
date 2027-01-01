#!/usr/bin/env python3
"""A parent waits for a child whose turn ends while no engine runs: is it told,
and what does the child's row say?   pr3_child_away.py <child> [seconds away] [parent]"""
import sys
from agents_lib import *
child, away, parent = sys.argv[1], int((sys.argv[2:] or ['12'])[0]), (sys.argv[3:] or ['claude'])[0]
rig = AgentsRig('pr3-child-away-%s-%s' % (child, os.path.basename(BIN)))
try:
    rig.start(); boss = rig.launch(parent, 'SAY boss-ready'); rig.has(boss, 'boss-ready'); rig.settled(boss)
    said = tool_said(shot(rig, boss, 'CALL spawn_agent ' + json.dumps({'provider': child, 'message': 'SLOW 8\nSAY child-report-gull', 'label': 'kid', 'cwd': rig.project, 'skipPermissions': True}), 120)).replace('\\"', '"')
    if 'sessionId' not in said: print(said[:600])
    id = re.search(r'"sessionId":\s*"([^"]+)"', said).group(1); print('child', id, rig.row(id).get('mode'), flush=True)
    rig.settled(boss); until(lambda: rig.row(id).get('mode') == 'responding', 20); time.sleep(1); rig.kill(); time.sleep(away); rig.start()
    for n in range(8):
        time.sleep(5); row = rig.row(id); news = [str(t) for k, t in rig.chat(boss) if k == 'user_message' and 'Worker' in str(t) or 'child-report-gull' in str(t) and 'CALL' not in str(t)]
        print('%2d s: child %s, last_turn %s, parent told %s' % (n * 5 + 5, row.get('mode'), json.dumps(row.get('last_turn'))[:120], bool(news)), flush=True)
        if news: break
    print('ok  ' if news else 'FAIL', 'the parent is told'); print('     child chat', rig.chat(id)[-1:])
finally: rig.close()
