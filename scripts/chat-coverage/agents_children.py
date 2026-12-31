#!/usr/bin/env python3
"""A parent (a Fleet Manager and an ordinary session) that spawns a child of
each provider with its own spawn_agent tool, and what it is told of the
child's end: last reply, wks-result, a cut-off turn, a stopped child, an engine
that was away meanwhile. Also report_progress and respawn_with.
   agents_children.py <parent provider> [ordinary] [-- child provider ...]"""
from agents_lib import *

parent = sys.argv[1]
ordinary = 'ordinary' in sys.argv
children = sys.argv[sys.argv.index('--') + 1:] if '--' in sys.argv else ['claude', 'codex', 'copilot', 'antigravity', 'acp', 'opencode', 'pi']
CAN = [c for c in children if c not in ('opencode', 'pi')]
rig = AgentsRig('agents-children-%s%s' % (parent, '-ordinary' if ordinary else ''))
table = Table('agents_children')
SCHEMA = {'type': 'object', 'required': ['word'], 'properties': {'word': {'type': 'string'}}}


def setup():
    acp = {'acp': {'agents': [{'id': 'oc', 'name': 'OpenCode over ACP', 'command': CLIS + '/opencode', 'args': ['acp']},
                              {'id': 'stop', 'name': 'Stand-in', 'command': HERE + '/agents_acp', 'args': []}]}}
    open(rig.config + '/config.yaml', 'w').write(json.dumps(acp) + '\n')


def task(word, *lines, result=True):
    """What the child is told to do: a report, with a wks-result block."""
    block = ['SAY ```wks-result', 'SAY ' + json.dumps({'word': word}), 'SAY ```'] if result else []
    return '\n'.join(list(lines) + ['SAY report of ' + word] + block)


def spawn(p, message, agent='oc', **more):
    """The parent starts a child; its id."""
    args = dict(provider=p, cwd=rig.project, message=message, label='kid-' + p, skipPermissions=True, **more)
    if p == 'acp': args['acpAgent'] = agent
    if not ordinary: args.setdefault('resultSchema', SCHEMA)
    said = tool_said(shot(rig, boss, 'CALL spawn_agent ' + json.dumps(args), 120))
    found = re.search(r'"sessionId"\s*:\s*"([^"]+)"', said.replace('\\"', '"'))
    if not found: raise RuntimeError('spawn_agent said: ' + said[:900])
    return found.group(1)


def told(id, *words, wait=90, since=0):
    """The hub's message to the parent about `id`."""
    def look():
        got = [t for k, t in rig.chat(boss)[since:] if k == 'user_message' and id in str(t) and 'CALL ' not in str(t)[:200]]
        ok = [t for t in got if all(w in t for w in words)]
        return bool(ok), 'told: %s' % (got or 'nothing; chat ends %s' % str(rig.chat(boss)[-3:])[:700])
    return until(look, wait)


def reached_model(word):
    return until(lambda: (any(role == 'user' and word in t and '[fleet]' in t for q in rig.requests() for role, t in q['turns']), 'no request with the notice'), 20)


def main():
    global boss
    setup(); rig.start()
    boss = rig.launch(parent, 'SAY ready', **({} if ordinary else {'manager': True}))
    rig.has(boss, 'ready'); rig.settled(boss)
    kids = {}
    for p in children:
        if p not in CAN:
            def refused():
                try: return False, 'started ' + spawn(p, 'SAY x')
                except RuntimeError as e: return 'spawn_agent said' in str(e), str(e)
            table.check('spawn_agent is refused with a reason', p, 'running', refused)
            continue
        word = 'mango-' + p
        def go():
            kids[p] = spawn(p, task(word, 'TOOL echo $((1000+7))-ran'))
            return True
        if not table.check('spawn_agent', p, 'running', go): continue
        want = [kids[p], 'report of ' + word] + ([] if ordinary else ['Structured result', '"word": "%s"' % word])
        table.check('told: reply%s' % ('' if ordinary else ' and wks-result'), p, 'running', lambda: told(*want))
        table.check('the notice reaches the model', p, 'running', lambda: reached_model('report of ' + word))
        table.check('get_conversation of the child', p, 'running', lambda: holds(tool_said(shot(rig, boss, 'CALL get_conversation ' + json.dumps({'sessionId': kids[p]}))), '1007-ran', 'report of ' + word))
        rig.settled(boss)
    # A second turn of the child, asked by the parent, is told too.
    for p, id in kids.items():
        n = len(rig.chat(boss))
        shot(rig, boss, 'CALL send_message ' + json.dumps({'sessionId': id, 'text': task('second-' + p)}))
        table.check('send_message to the child, told of its reply', p, 'running', lambda: told(id, 'report of second-' + p, since=n))
    # The engine is killed while each child works, and is away when it ends.
    for p in list(kids):
        table.check('spawn_agent (slow)', p, 'engine away', lambda: kids.__setitem__(p, spawn(p, task('away-' + p, 'SLOW 8'))) or True)
    n = len(rig.chat(boss)); rig.settled(boss)
    rig.kill(); time.sleep(12); rig.start()
    for p, id in kids.items():
        table.check('child ended while the engine was away: told', p, 'engine away', lambda: told(id, 'report of away-' + p, *([] if ordinary else ['"word": "away-%s"' % p])))
        table.check('  told once', p, 'engine away', lambda: (sum(id in str(t) and 'report of away-' in str(t) for k, t in rig.chat(boss) if k == 'user_message' and 'CALL ' not in str(t)[:200]) == 1, 'more than once'))
    # A child that the user stops in the middle of its turn.
    rig.settled(boss)
    for p in list(kids):
        def stop():
            id = kids[p] = spawn(p, task('never-' + p, 'SLOW 40')); n = len(rig.chat(boss))
            until(lambda: rig.row(id).get('mode') == 'responding', 20); time.sleep(1); rig.end(id)
            return told(id, 'kid-' + p, since=n)
        table.check('child stopped in its turn: told', p, 'child stopped', stop)
    rig.settled(boss)
    respawn(kids, 'child stopped'); rig.settled(boss)
    rig.restart(); time.sleep(3)
    respawn(kids, 'stopped+up')
    if not ordinary: cut_off()
    progress()
    table.save(rig)


def respawn(kids, phase):
    """The clone is given the original task, read from the chat of the stopped child."""
    for p, id in list(kids.items()):
        def go():
            said = tool_said(shot(rig, boss, 'CALL respawn_with ' + json.dumps({'sessionId': id, 'amendment': 'Do it short.\nSAY corrected-%s' % p}), 120)).replace('\\"', '"')
            found = re.search(r'"sessionId"\s*:\s*"([^"]+)"', said)
            if not found: return False, said[:900]
            new = found.group(1)
            first = until(lambda: next((t for k, t in rig.chat(new) if k == 'user_message'), None), 40)
            rig.end(new)
            return holds(str(first), 'report of never-' + p, 'CORRECTION FROM YOUR DISPATCHER', 'corrected-' + p)
        table.check('respawn_with takes the task from the chat', p, phase, go)
        rig.settled(boss)


def cut_off():
    """A reply with a valid result, in a turn the agent ends short (stand-in)."""
    for reason in ('end_turn', 'max_tokens', 'refusal', 'max_turn_requests'):
        def go():
            id = spawn('acp', task('cut-' + reason, 'STOP ' + reason), agent='stop')
            return told(id, '"word": "cut-%s"' % reason, 'report of cut-' + reason)
        table.check('result of a turn ended by %s' % reason, 'acp stand-in', 'running', go)
        rig.settled(boss)


def progress():
    for p in [c for c in CAN if c in HUB_TOOLS]:
        def go():
            id = spawn(p, 'CALL report_progress ' + json.dumps({'note': 'halfway-' + p}) + '\n' + task('done-' + p))
            return both(told(id, 'halfway-' + p), told(id, 'report of done-' + p))
        table.check('report_progress, then the finish', p, 'running', go)
        rig.settled(boss)


if __name__ == '__main__':
    try: main()
    finally: rig.close()
