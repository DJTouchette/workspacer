#!/usr/bin/env python3
"""What a Codex session's row says of a subagent from its start to its end."""
from apps_lib import *
from rig import HERE
rig = Rig('pr3-substatus-' + os.path.basename(BIN)); rig.fake = subprocess.Popen(['python3', HERE + '/agents_model.py', str(rig.model), rig.log]); up(rig)
try:
    id = rig.launch('codex', 'OWN\nCALL spawn_agent ' + json.dumps({'message': 'inner\nSLOW 12\nSAY inner-end'}) + '\nSAY parent-done'); t = time.time(); last = None
    while time.time() - t < 25:
        r = rig.row(id); now = (r.get('mode'), [(k['status'], k.get('lastToolName')) for k in r.get('subagents') or []])
        if now != last: print('%5.1f s' % (time.time() - t), now, flush=True); last = now
        time.sleep(0.2)
    print('the model was asked:', [(round(q['t'] - t, 1) if isinstance(q.get('t'), float) else q.get('t'), str(q['answer'])[:60]) for q in rig.requests()])
finally: rig.close()
