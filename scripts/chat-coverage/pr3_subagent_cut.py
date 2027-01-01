#!/usr/bin/env python3
"""A subagent at work while the engine is killed: is its chat whole and is it
listed, while it works, after it ended unseen, stopped, with the files gone,
and for a session from before the saved chats (chats.db gone).
   pr3_subagent_cut.py claude|codex"""
import sys
from agents_lib import *
p = sys.argv[1]; rig, table = AgentsRig('pr3-subagent-cut-' + p), Table('pr3_subagent_cut')
WORK = 'TOOL echo $((1000+9))-ran\nSLOW 12\nSAY child one two three four five six seven eight done-ibis'
TOOL = {'claude': ('Agent', {'description': 'look', 'prompt': WORK, 'subagent_type': 'general-purpose', 'run_in_background': True}), 'codex': ('spawn_agent', {'message': WORK})}[p]


def look(phase, *words):
    row = rig.row(id); subs = row.get('subagents') or []
    table.check('listed', p, phase, lambda: (len(subs) == 1, subs)); print('       status %s, tokens %s' % ([s.get('status') for s in subs], [s.get('tokens') or s.get('usage') for s in subs]))
    kid = kids[0] if kids else (subs or [{}])[0].get('id'); kid and not kids and kids.append(kid)
    def chat(): r = rig.bus('sessions.subagentConversation', {'sessionId': id, 'agentId': kid}); return r
    table.check('chat holds ' + str(words[-1]), p, phase, lambda: holds(chat(), *words))
    table.check('each once', p, phase, lambda: (lambda t: (all(t.count(w) == 1 for w in ('1009-ran', 'done-ibis') if w in words), {w: t.count(w) for w in words}))('\n'.join(str(i.get('text') or i.get('content')) for i in chat()['items'] if i['kind'] in ('assistant_text', 'tool_result'))))
    table.check("parent's chat is its own", p, phase, lambda: (not [t for k, t in rig.chat(id) if k == 'assistant_text' and 'child one' in str(t)], rig.chat(id)[-4:]))


try:
    kids = []; rig.start(); id = rig.launch(p, 'OWN\nCALL %s %s\nSAY parent-ibis' % (TOOL[0], json.dumps(TOOL[1])))
    until(lambda: rig.row(id).get('subagents'), 30); time.sleep(4); look('at work', '1009-ran')
    rig.kill(); time.sleep(1); rig.start(); time.sleep(1); look('killed, at work', '1009-ran')
    rig.kill(); time.sleep(13); rig.start(); time.sleep(4); look('ended unseen', '1009-ran', 'done-ibis')
    rig.settled(id); rig.end(id); time.sleep(1); look('stopped', '1009-ran', 'done-ibis')
    rig.restart(); time.sleep(1); look('stopped+up', '1009-ran', 'done-ibis')
    rig.stop(); shutil.copytree(rig.home, rig.root + '/home-kept', symlinks=True)
    for own in ('.claude/projects', '.codex/sessions'): shutil.rmtree(rig.home + '/' + own, ignore_errors=True)
    rig.start(); look('files gone', '1009-ran', 'done-ibis'); rig.stop()
    shutil.rmtree(rig.home); shutil.copytree(rig.root + '/home-kept', rig.home, symlinks=True)
    for f in os.listdir(rig.root + '/data'):
        if f.startswith('chats.db'): os.remove(rig.root + '/data/' + f)
    rig.start(); look('imported', '1009-ran', 'done-ibis')
    table.save(rig)
finally: rig.close()
