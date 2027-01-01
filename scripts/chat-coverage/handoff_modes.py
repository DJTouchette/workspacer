#!/usr/bin/env python3
"""Changes that restart an agent or its process keep the chat whole: model,
effort, permission mode, end and resume, another account. And what is counted
(turns, tokens, cost) before and after a restart.   handoff_modes.py <provider>"""
import sys
from handoff_rig import *

provider = sys.argv[1]
rig = Rig('handoff-modes-' + provider); rig.who = provider
MODEL = {'claude': 'opus', 'codex': 'gpt-5.4-mini', 'copilot': 'fake-model-two', 'opencode': 'fake/fake-model', 'pi': 'fake/fake-model'}.get(provider, 'other')
N = [0]


def ask(n): return 'ask-%d-mango\nTOOL echo tool-%d-ran\nSAY said-%d-kiwi' % (n, n, n)
def said(id): return [w for k, t in rig.chat(id) for n in range(1, 30) for w in ('ask-%d-mango' % n, 'said-%d-kiwi' % n) if k in ('user_message', 'assistant_text') and str(t).startswith(w)]
def want(n): return [w for k in range(1, n + 1) for w in ('ask-%d-mango' % k, 'said-%d-kiwi' % k)]


def counted(id):
    r = rig.row(id); u = r.get('usage') or {}; s = r.get('status_line') or {}
    return dict(mode=r.get('mode'), prompts=r.get('user_prompts'), tools=r.get('tool_calls'), usage=u, line={k: v for k, v in s.items() if 'cost' in k or 'token' in k or 'context' in k or k.startswith('model')})
def cost(id): c = counted(id); return max([v for d in (c['usage'], c['line']) for k, v in d.items() if 'cost' in k and isinstance(v, (int, float))] or [0])


def tokens(id):
    c = counted(id); return max((c['usage'].get('cache') or {}).get('fresh', 0), c['line'].get('total_input_tokens') or 0, 0)


def turn(id, what):
    N[0] += 1; n = N[0]; at = len(rig.requests()); told = len(rig.told())
    sent = rig.tried(lambda: rig.say(id, ask(n)))
    rig.check(what + ': goes on', lambda: (rig.has(id, 'said-%d-kiwi' % n, 45), dict(sent=sent, row=rig.row(id).get('mode'), chat=rig.chat(id)[-4:]))); rig.settled(id)
    rig.check(what + ': chat whole', lambda: (said(id) == want(n), said(id)))
    calls = [i for i in rig.items(id) if i['kind'] == 'tool_use']
    rig.check(what + ': one tool call a turn', lambda: (len(calls) == n, [c.get('id') for c in calls]))
    if n > 1:
        if provider in STAND_IN: rig.check(what + ': its agent remembers', lambda: ('said-1-kiwi' in rig.told()[-1].get('remembers', ''), rig.told()[-1]))
        else: rig.check(what + ': its agent remembers', lambda: rig.heard(at, 'said-1-kiwi', 'ask-%d-mango' % n))


def change(id, what, method, **p):
    r = rig.tried(lambda: rig.bus(method, dict({'sessionId': id}, **p), timeout=120)); rig.tell(what, r)
    rig.check(what + ': accepted, or refused with a reason', lambda: (isinstance(r, dict) and (r.get('ok') is not False or r.get('error')) or 'REFUSED' in r, r))
    time.sleep(1); rig.settled(id); turn(id, what)


def main():
    rig.start(); rig.phase = 'running'
    if provider == 'claude':
        # A second account: its own folder.
        other = rig.home + '/.claude-two'; os.makedirs(other); shutil.copy(rig.home + '/.claude/settings.json', other); shutil.copy(rig.home + '/.claude.json', other + '/.claude.json')
    N[0] = 1; id = rig.launch(provider, ask(1)); rig.check('turn one', lambda: (rig.has(id, 'said-1-kiwi'), rig.chat(id))); rig.settled(id)
    turn(id, 'message'); time.sleep(2)
    a = counted(id); rig.tell('counted', a); costs = [cost(id)]; tk = [tokens(id)]
    rig.check('counted: prompts and tool calls', lambda: ((a['prompts'], a['tools']) == (2, 2), a))
    rig.phase = 'killed+up'; rig.restart(); rig.settled(id); time.sleep(1); b = counted(id); rig.tell('counted', b); costs.append(cost(id)); tk.append(tokens(id))
    rig.check('counted: prompts and tool calls', lambda: ((b['prompts'], b['tools']) == (2, 2), b))
    rig.check('counted: as before', lambda: (b['usage'] == a['usage'] and costs[0] == costs[1], [a, b]))
    turn(id, 'message'); time.sleep(1); b = counted(id); rig.tell('counted after turn 3', b); costs.append(cost(id)); tk.append(tokens(id))
    rig.phase = 'stopped'; rig.end(id); time.sleep(1); b = counted(id); rig.tell('counted', b); costs.append(cost(id)); tk.append(tokens(id))
    rig.phase = 'stopped+up'; rig.restart(); b = counted(id); rig.tell('counted', b); costs.append(cost(id)); tk.append(tokens(id))
    rig.resume(provider, id); turn(id, 'resumed'); time.sleep(1); b = counted(id); rig.tell('counted after turn 4', b); costs.append(cost(id)); tk.append(tokens(id))
    rig.check('cost: 2 turns, up, 3 turns, stopped, up, 4 turns', lambda: (costs[0] == costs[1] and costs[2] == costs[3] == costs[4] and (costs[0] == 0 or abs(costs[2] / costs[0] - 1.5) < .1 and abs(costs[5] / costs[0] - 2) < .15), costs))
    if tk[0]: rig.check('tokens: as before the restart, then on', lambda: (tk[1] == tk[0] and abs(tk[2] / tk[0] - 1.5) < .1 and tk[3] == tk[2] and abs(tk[5] / tk[0] - 2) < .15, tk))
    if tk[0]: rig.check('tokens: a stopped session has them after a restart', lambda: (tk[4] == tk[3], tk))
    rig.phase = 'changes'
    change(id, 'setModel', 'sessions.setModel', model=MODEL)
    change(id, 'setEffort', 'sessions.setEffort', effort='high')
    change(id, 'setPermissionMode', 'sessions.setPermissionMode', mode={'claude': 'acceptEdits', 'codex': 'ask'}.get(provider, 'yolo'))
    if provider in ('pi', 'opencode'):
        r = rig.tried(lambda: rig.bus('sessions.endAndResume', {'sessionId': id})); rig.tell('endAndResume (the hub starts neither)', [r, rig.row(id).get('mode')])
        if rig.row(id).get('mode') == 'stopped': rig.resume(provider, id)
    else: change(id, 'endAndResume', 'sessions.endAndResume')
    if provider == 'claude':
        p = rig.tried(lambda: rig.bus('profiles.add', {'name': 'Two', 'configDir': rig.home + '/.claude-two'})); rig.tell('profile', p)
        two = (p.get('profile') or p).get('id') or next(x['id'] for x in rig.bus('profiles.list', {})['profiles'] if x['name'] == 'Two')
        change(id, 'other account', 'sessions.endAndResume', profileId=two)
        rig.check('other account: runs there', lambda: (bool(glob.glob(rig.home + '/.claude-two/projects/*/*.jsonl')), rig.row(id).get('transcript_path')))
    rig.restart(); rig.settled(id); turn(id, 'after all, killed+up')


if __name__ == '__main__':
    try: main()
    finally: rig.close()
