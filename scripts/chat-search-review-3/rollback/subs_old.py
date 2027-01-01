"""Subagents started on an older version (real Codex, Copilot, OpenCode): are their words found on head, and do they open; compared with the same made on head.
   subs_old.py OLD [stop|kill]      source kit/env.sh first"""
import sys
sys.path.insert(0, '/tmp/claude-0/s/685939380405/scratchpad/kit')
argv, sys.argv = sys.argv, sys.argv[:1]
import rig as shared
from search_life_lib import *
from lib import NEW
from lib import NEW
T = {'claude': ('Agent', lambda w: {'description': 'look', 'prompt': w, 'subagent_type': 'general-purpose', 'run_in_background': False}), 'codex': ('multi_agent_v1/spawn_agent', lambda w: {'message': w}),
     'copilot': ('task', lambda w: {'description': 'look', 'prompt': w, 'agent_type': 'general-purpose', 'name': 'looker'}), 'opencode': ('task', lambda w: {'description': 'look', 'prompt': w, 'subagent_type': 'general'})}
old, hard = argv[1], 'kill' in argv; rig = Rig('subs-' + old); ids = {}
use = lambda v: setattr(shared, 'BIN', S + '/bin/%s/dev' % v)
def begin(by):
    for p in ('codex', 'copilot', 'opencode'):
        t, a = T[p]; k = by + p; ids[k] = rig.launch(p, 'OWN\nCALL %s %s\nSAY parentsaid%s' % (t, json.dumps(a('TOOL echo ran\nSAY childsaid%s' % k)), k)); rig.has(ids[k], 'parentsaid' + k, 120); rig.settled(ids[k]); time.sleep(2)
def look(phase):
    for k, i in ids.items():
        hits = [h for h in find(rig, 'childsaid' + k)[0] if h['session_id'] == i]; kids = [h for h in hits if h.get('agent_id')]; inc = find(rig, 'childsaid' + k)[1]
        opens = [rig.http('GET', '/sessions/%s/subagents/%s/conversation' % (i, h['agent_id']))[0] for h in kids]
        print('%-18s %-14s parent found %s; the subagent\'s own chat found %s, opens %s; listed %d; incomplete %s' % (phase, k, any(h['session_id'] == i for h in find(rig, 'parentsaid' + k)[0]), len(kids), opens, len(rig.row(i).get('subagents') or []), inc), flush=True)
try:
    use(NEW); rig.start(); time.sleep(4); begin('head'); look('head'); (rig.kill if hard else rig.stop)()
    use(old); rig.start(); time.sleep(4); begin(old); (rig.kill if hard else rig.stop)()
    use(NEW); rig.start(); look('head again'); time.sleep(15); look('head, 15 s later')
finally: rig.close()
