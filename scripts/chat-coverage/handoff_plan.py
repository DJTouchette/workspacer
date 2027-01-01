#!/usr/bin/env python3
"""The plan and the cost a session's row shows: running, after an engine
restart, stopped, and resumed.   handoff_plan.py <provider>
`mine` and antigravity report both through handoff_agent.py, a stand-in."""
import sys
from handoff_rig import *

provider = sys.argv[1]
STEPS = ['first-step', 'second-step']


def plan():
    if provider == 'codex': return 'CALL update_plan ' + json.dumps({'plan': [{'step': STEPS[0], 'status': 'in_progress'}, {'step': STEPS[1], 'status': 'pending'}]})
    if provider in ('opencode', 'acp'): return 'CALL todowrite ' + json.dumps({'todos': [{'content': s, 'status': 'in_progress' if not n else 'pending', 'priority': 'medium', 'id': str(n)} for n, s in enumerate(STEPS)]})
    if provider == 'claude': return '\n'.join('CALL TaskCreate ' + json.dumps({'subject': s, 'description': s, 'activeForm': s}) for s in STEPS)
    if provider == 'copilot': return 'CALL sql ' + json.dumps({'description': 'plan', 'query': "INSERT INTO todos (id, title, description, status) VALUES ('a', '%s', 'x', 'in_progress'), ('b', '%s', 'y', 'pending')" % tuple(STEPS)})
    return 'PLAN ' + '|'.join(STEPS)


class Rig(Rig):
    # Claude Code keeps its task tools behind a search otherwise.
    def env(self): return dict(super().env(), ENABLE_TOOL_SEARCH='false')


rig = Rig('handoff-plan-' + provider); rig.who = provider


def money(id):
    r = rig.row(id); return max([v for d in (r.get('usage') or {}, r.get('status_line') or {}) for k, v in d.items() if 'cost' in k and isinstance(v, (int, float))] or [0])
def shows(id): p = rig.row(id).get('plan'); return all(s in json.dumps(p) for s in STEPS), dict(plan=p, items=[k for k, _ in rig.chat(id)])
def look(id, cost):
    rig.check('row has the plan', lambda: shows(id))
    rig.check('hub row has the plan', lambda: (all(s in json.dumps(rig.bus('sessions.snapshot', {'sessionId': id})) for s in STEPS), ''))
    rig.check('chat has the plan', lambda: ('plan' in [i['kind'] for i in rig.items(id)], [i['kind'] for i in rig.items(id)]))
    rig.check('chat has the plan once', lambda: ([i['kind'] for i in rig.items(id)].count('plan') <= (2 if provider == 'claude' else 1), [i['kind'] for i in rig.items(id)]))
    if provider in STAND_IN: rig.check('row has the cost', lambda: (abs(money(id) - cost) < 0.01, 'shows %s, should be %s' % (money(id), cost)))


def turn(id, n, cost, how=None):
    text = 'ask-%d-mango\n%sSAY said-%d-kiwi' % (n, 'COST %s\n' % cost if provider in STAND_IN else '', n)
    (how or (lambda t: rig.say(id, t)))(text)
    rig.check('turn %d' % n, lambda: (rig.has(id, 'said-%d-kiwi' % n, 40), rig.chat(id)[-4:])); rig.settled(id); time.sleep(1)


def main():
    rig.start(); rig.phase = 'running'
    id = rig.launch(provider, 'ask-1-mango\n%s\n%sSAY said-1-kiwi' % (plan(), 'COST 3.0\n' if provider in STAND_IN else ''))
    rig.check('turn 1', lambda: (rig.has(id, 'said-1-kiwi'), rig.chat(id))); rig.settled(id); time.sleep(1); look(id, 3.0)
    rig.phase = 'killed+up'; rig.restart(); rig.settled(id); time.sleep(1); look(id, 3.0); turn(id, 2, 3.5); look(id, 3.5)
    rig.phase = 'stopped'; rig.end(id); time.sleep(1); look(id, 3.5)
    rig.phase = 'resumed'; turn(id, 3, 4.0, lambda t: rig.launch(provider, t, resume=id)); look(id, 4.0)
    rig.phase = 'stopped+up'; rig.end(id); time.sleep(1); rig.restart(); look(id, 4.0)
    rig.phase = 'resumed, +up'; turn(id, 4, 4.5, lambda t: rig.launch(provider, t, resume=id)); look(id, 4.5)


if __name__ == '__main__':
    try: main()
    finally: rig.close()
