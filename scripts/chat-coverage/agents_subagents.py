#!/usr/bin/env python3
"""A subagent the agent starts itself (Claude's Agent, Codex' spawn_agent,
Copilot's and OpenCode's task): is it on the parent's row, can its chat be
read, and does the parent's own chat stay its own. Running, after an engine
kill, stopped, stopped with a new engine.   agents_subagents.py [provider ...]"""
from agents_lib import *

providers = sys.argv[1:] or ['claude', 'codex', 'copilot', 'opencode', 'acp']
rig, table = AgentsRig('agents-sub-' + providers[0]), Table('agents_subagents')
WORK = 'TOOL echo $((1000+9))-ran\nSAY child-said-%s'
TASK = {'claude': ('Agent', lambda w: {'description': 'look', 'prompt': w, 'subagent_type': 'general-purpose', 'run_in_background': False}),
        'codex': ('spawn_agent', lambda w: {'message': w}),
        'copilot': ('task', lambda w: {'description': 'look', 'prompt': w, 'agent_type': 'general-purpose', 'name': 'looker'}),
        'opencode': ('task', lambda w: {'description': 'look', 'prompt': w, 'subagent_type': 'general'}),
        'acp': ('task', lambda w: {'description': 'look', 'prompt': w, 'subagent_type': 'general'})}


def main():
    rig.start(); ids = {}
    for p in providers:
        tool, args = TASK[p]
        ids[p] = rig.launch(p, 'OWN\nCALL %s %s\nSAY parent-done-%s' % (tool, json.dumps(args(WORK % p)), p))
        table.check('the parent ends its turn', p, 'running', lambda: (rig.has(ids[p], 'parent-done-' + p, 90), rig.chat(ids[p])[-5:]))
        rig.settled(ids[p])
        until(lambda: any(q['answer'].get('text') == 'child-said-' + p for q in rig.requests()), 30); time.sleep(2)
        print('     tool said: ' + tool_said(rig.items(ids[p]))[:300].replace('\n', ' | '), flush=True)
    kids = {}
    def phase(name):
        for p, id in ids.items():
            subs = rig.row(id).get('subagents') or []
            table.check('listed on the row', p, name, lambda: (len(subs) == 1, 'subagents: %s' % json.dumps(subs)[:500]))
            if subs: kids[p] = subs[0]['id']
            bus = rig.bus('sessions.snapshot', {'sessionId': id})
            table.check('listed in sessions.snapshot', p, name, lambda: (bool(bus.get('subagents')), 'keys %s' % sorted(bus)))
            if p in kids:
                table.check('sessions.subagentConversation', p, name, lambda: holds(rig.bus('sessions.subagentConversation', {'sessionId': id, 'agentId': kids[p]}), '1009-ran', 'child-said-' + p))
            def own():
                chat = rig.chat(id)
                stray = [t for k, t in chat if k == 'user_message' and str(t).startswith('TOOL echo')] + [t for k, t in chat if k == 'assistant_text' and str(t).startswith('child-said')]
                return not stray, 'the child\'s words as the parent\'s own: %s' % stray
            table.check("parent's chat holds only its own words", p, name, own)
            # What the parent was given back is part of its chat.
            if p != 'codex': table.check("the child's answer is in the parent's chat", p, name, lambda: holds(tool_said(rig.items(id)), 'child-said-' + p))
    phase('running')
    rig.restart(); time.sleep(3); phase('restarted')
    for id in ids.values(): rig.end(id)
    time.sleep(1); phase('stopped')
    rig.restart(); time.sleep(3); phase('stopped+up')
    table.save(rig)


if __name__ == '__main__':
    try: main()
    finally: rig.close()
