#!/usr/bin/env python3
"""The engine is killed while a subagent (and, for Claude, a workflow and a
background command) is at work: is the subagent's chat whole afterwards, is its
card finished, do the Runs overlay, workflow progress and task output go on,
and is all of it still there stopped, restarted and with the provider's files
gone?   pr3_apps_midwork.py <claude|codex>"""
import sys
from apps_lib import *
from rig import HERE

p = sys.argv[1]; rig = Rig('pr3-midwork-' + p)
INNER = 'inner-question-lemon\nTOOL echo $((70+7))-date\nSLOW 14\nSAY inner-answer-pear ' + ' '.join('nn%02d' % i for i in range(30)) + ' inner-end-fig'
SUB = {'claude': 'CALL Agent ' + json.dumps({'description': 'look-around', 'prompt': INNER, 'subagent_type': 'general-purpose', 'run_in_background': True}),
       'codex': 'OWN\nCALL spawn_agent ' + json.dumps({'message': INNER})}[p]
FLOW = """export const meta = {name: 'fruit-flow', description: 'Looks at fruit', phases: [{title: 'Peel'}]}
phase('Peel')
const said = await agent('flow-question-lime\\nTOOL echo $((80+8))-flow\\nSLOW 14\\nSAY flow-answer-plum', {label: 'peeler', phase: 'Peel'})
return said"""


def kids(id): return rig.row(id).get('subagents') or []


def look(id, phase, flow, task):
    row_ = rig.row(id); print('   ', phase, 'mode', row_.get('mode'), 'kids', [(k['id'][:8], k.get('status'), k.get('description'), k.get('tokens'), k.get('lastToolName')) for k in kids(id)], 'tasks', json.dumps(row_.get('tasks') or row_.get('backgroundTasks'))[:500])
    ended = phase != 'running'
    for k in kids(id):
        try: said = rig.bus('sessions.subagentConversation', {'sessionId': id, 'agentId': k['id']})
        except Refused as e: said = str(e)
        t = json.dumps(said); answers = [i.get('text') for i in said.get('items', []) if i['kind'] == 'assistant_text'] if isinstance(said, dict) else []
        inner = 'inner-question' in t or 'flow-question' not in t
        want = 'inner-end-fig' if inner else 'flow-answer-plum'
        check(p, phase, 'chat of subagent ' + ('inner' if inner else 'of the workflow'), ('77-date' in t or '88-flow' in t) and (not ended or sum(a.count(want) for a in answers) == 1), t[:900])
        if ended: check(p, phase, 'its card is finished', k.get('status') in ('complete', 'completed'), k)
    tui = Tui(rig, 150, 60, name=re.sub(r'\W', '', phase)).start()
    try:
        if row(p) not in tui.screen(): tui.keys('Space', 'x', pause=1)
        tui.open(row(p)); tui.keys('W', pause=2); s = trim(tui.screen()); tui.save('pr3-mid-runs-%s-%s' % (p, phase.replace(' ', '-')))
        lines = [l.strip('│ ') for l in s.splitlines()]; print('\n'.join('       | ' + l[34:140] for l in s.splitlines() if re.search('look-around|fruit|peel|Peel|subagent|workflow|general|codex ', l)))
        check(p, phase, 'tui overlay has the subagent', bool(re.search(r'[◐✓×].*(look-around|inner-question)', s)), s[-900:])
        if flow: check(p, phase, 'tui overlay has the workflow', 'fruit-flow' in s, s[-900:])
        if ended: check(p, phase, 'tui overlay: nothing still runs', '◐' not in s, s[-900:])
    finally: tui.close()
    if flow:
        for m, a in (('claude.workflows', {}), ('workflows.runs', {'sessionId': id})):
            try: print('      ', m, json.dumps(rig.bus(m, a))[:700])
            except Refused as e: pass
    for t in (row_.get('tasks') or []):
        try: out = json.dumps(rig.bus('sessions.taskOutput', {'sessionId': id, 'taskId': t['id']}))
        except Refused as e: out = str(e)
        print('       task', t.get('taskType'), t.get('status'), out[:300])


def main():
    rig.fake = subprocess.Popen(['python3', HERE + '/agents_model.py', str(rig.model), rig.log])
    up(rig); id = named(rig, p, 'question-1-mango\nSAY answer-1-kiwi'); rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    flow = task = p == 'claude'
    more = '\nCALL Workflow %s\nCALL Bash %s' % (json.dumps({'script': FLOW}), json.dumps({'command': 'for i in $(seq 1 25); do echo tick-$i; sleep 1; done; echo ticks-over', 'run_in_background': True, 'description': 'ticks'})) if flow else ''
    rig.say(id, 'question-2-mango\n%s%s\nSAY answer-2-kiwi' % (SUB, more)); rig.has(id, 'answer-2-kiwi', 60); time.sleep(3)
    print([(k, str(t)[:200]) for k, t in rig.chat(id)][-9:])
    look(id, 'running', flow, task); rig.kill(); time.sleep(1); up(rig); time.sleep(22); rig.settled(id); look(id, 'killed+up', flow, task)
    print('   chat:', [(k, str(t)[:160]) for k, t in rig.chat(id)][-8:])
    rig.end(id); time.sleep(1.5); look(id, 'stopped', flow, task); rig.restart(); time.sleep(1); look(id, 'stopped+up', flow, task)
    rig.stop()
    for d in ('/.claude/projects', '/.codex/sessions'):
        if os.path.exists(rig.home + d): shutil.move(rig.home + d, rig.root + '/gone' + d.replace('/', '_'))
    up(rig); time.sleep(1); look(id, 'files gone', False, task)
    done(rig, 'pr3_apps_midwork')


if __name__ == '__main__':
    try: main()
    finally: rig.close()
