#!/usr/bin/env python3
"""A background subagent works while the engine is killed and started again:
when do the engine's row, the hub's and a client's events say that it is done?
  pr3_sub_after_kill.py <claude|codex> [seconds it works] [flow]"""
import sys
from apps_lib import *
from rig import HERE
p = sys.argv[1]; slow = int(sys.argv[2]) if len(sys.argv) > 2 else 25
rig = Rig('pr3-subkill-%s-%s' % (p, os.path.basename(BIN))); rig.fake = subprocess.Popen(['python3', HERE + '/agents_model.py', str(rig.model), rig.log]); up(rig)
INNER = 'inner-question-lemon\nTOOL echo $((70+7))-date\nSLOW %d\nSAY inner-answer-pear' % slow
SUB = {'claude': 'CALL Agent ' + json.dumps({'description': 'look-around', 'prompt': INNER, 'subagent_type': 'general-purpose', 'run_in_background': True}), 'codex': 'OWN\nCALL spawn_agent ' + json.dumps({'message': INNER})}[p]
try:
    id = rig.launch(p, 'question-1-mango\nSAY answer-1-kiwi'); rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    rig.say(id, 'question-2-mango\n%s%s\nSAY answer-2-kiwi' % (SUB, '\nCALL Bash ' + json.dumps({'command': 'sleep 30; echo over', 'run_in_background': True, 'description': 'ticks'}) if 'flow' in sys.argv else '')); rig.has(id, 'answer-2-kiwi'); t = time.time(); time.sleep(5)
    rig.kill(); time.sleep(2); up(rig); last = None
    def kids(r): return [(k.get('status'), k.get('startedAt'), k.get('completedAt'), k.get('durationMs')) for k in r.get('subagents') or []]
    while time.time() - t < slow + 45:
        r = rig.row(id); h = rig.bus('sessions.snapshot', {'sessionId': id}); now = ('hub', h.get('mode') or h.get('status'), kids(h))
        if now != last: print('%5.1f s' % (time.time() - t), now, flush=True); last = now
        time.sleep(0.3)
    r = rig.row(id); check(p, 'killed+up', 'the finished subagent is shown as finished', all(s == 'complete' for s, _ in kids(r)), kids(r)); check(p, 'killed+up', 'the hub too', all(s == 'complete' for s, _ in kids(h)), kids(h))
    print('tasks', json.dumps({k: v for k, v in r.items() if 'task' in k.lower()})[:900])
finally: rig.close()
