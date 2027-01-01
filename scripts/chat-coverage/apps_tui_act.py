#!/usr/bin/env python3
"""What the terminal app does with a chat, for one provider: the Changes pane
for its own edit tool, the Runs overlay for its own subagents, handing it on,
writing to it once it is stopped or paused, and resuming it with S.
  apps_tui_act.py <provider> [--direct]"""
import sys
from apps_lib import *

p = sys.argv[1]; direct = '--direct' in sys.argv
rig = Rig('apps-tui-act-' + p + ('-direct' if direct else ''))
folder = rig.project + '/' + row(p)
f = folder + '/changed-file.txt'
stand_in = p == 'antigravity'
patch = "*** Begin Patch\n*** Update File: changed-file.txt\n@@\n-alpha\n+beta\n+gamma\n*** End Patch"
EDIT = {  # each agent's own edit tool: one line becomes two
    'claude': [('Read', {'file_path': f}), ('Edit', {'file_path': f, 'old_string': 'alpha', 'new_string': 'beta\ngamma'})],
    'codex': [('exec_command', {'cmd': "apply_patch <<'EOF'\n%s\nEOF" % patch})],
    'copilot': [('edit', {'path': f, 'old_str': 'alpha', 'new_str': 'beta\ngamma'})],
    'opencode': [('read', {'filePath': f}), ('edit', {'filePath': f, 'oldString': 'alpha', 'newString': 'beta\ngamma'})],
    'pi': [('edit', {'path': f, 'edits': [{'oldText': 'alpha', 'newText': 'beta\ngamma'}]})],
}
EDIT['acp'] = EDIT['opencode']
NEW = {'claude': ('Write', {'file_path': folder + '/new-file.txt', 'content': 'one\ntwo\n'}),
       'copilot': ('create', {'path': folder + '/new-file.txt', 'file_text': 'one\ntwo\n'}),
       'pi': ('write', {'path': folder + '/new-file.txt', 'content': 'one\ntwo\n'})}
SUB = {'claude': ('Agent', {'description': 'look-around', 'prompt': 'SAY subagent-said-plum', 'subagent_type': 'general-purpose'}),
       'copilot': ('task', {'description': 'look-around', 'prompt': 'SAY subagent-said-plum', 'agent_type': 'general-purpose', 'name': 'look-around'}),
       'opencode': ('task', {'description': 'look-around', 'prompt': 'SAY subagent-said-plum', 'subagent_type': 'general'})}
SUB['acp'] = SUB['opencode']


def calls(*list): return '\n'.join('CALL %s %s' % (n, json.dumps(a)) for n, a in list)


def c(phase, what, ok, why=''): return check(p, phase, 'tui%s %s' % (' --direct' if direct else '', what), ok, why, stand_in)


def write(tui, text):
    tui.open(row(p)); tui.keys('i', pause=0.4); tui.type(text, 0.4); tui.keys('Enter', pause=1.5)
    said = tui.screen().splitlines()[0]
    return said


def main():
    os.makedirs(folder); open(f, 'w').write('alpha\n')
    up(rig)
    id = named(rig, p, 'question-1-mango\n' + (calls(*EDIT[p]) + '\n' if p in EDIT else '') + 'SAY answer-1-kiwi')
    rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    tui = Tui(rig, 150, 60).start(direct)
    try:
        print('   shown as:', [l.strip('│ ') for l in tui.screen().splitlines() if row(p) in l][:1])
        if p in EDIT:
            print('   file:', repr(open(f).read()), 'saved call:', [(i.get('name'), i.get('input')) for i in rig.items(id) if i['kind'] == 'tool_use'][-1:])
            tui.open(row(p)); tui.keys('Space', 'd', pause=0.8); s = tui.screen(); tui.save('tui-changes-' + p); tui.keys('Escape')
            pane = '\n'.join(l for l in s.splitlines() if 'changed-file.txt' in l and '+' in l)
            c('running', 'changes pane: an edit', bool(re.search(r'\+2\s+[−-]1', pane)), trim(s))
        if p in NEW:
            rig.say(id, calls(NEW[p]) + '\nSAY answer-n-kiwi'); rig.has(id, 'answer-n-kiwi'); rig.settled(id)
            tui.open(row(p)); tui.keys('Space', 'd', pause=0.8); s = tui.screen(); tui.keys('Escape')
            c('running', 'changes pane: a new file', any('new-file.txt' in l and '+2' in l for l in s.splitlines()), trim(s))
        if p in SUB:
            rig.say(id, calls(SUB[p]) + '\nSAY answer-s-kiwi'); rig.has(id, 'answer-s-kiwi'); rig.settled(id); time.sleep(2)
            print('   subagents in the row:', json.dumps(rig.row(id).get('subagents'))[:300], '| hub:', json.dumps(rig.bus('sessions.snapshot', {'sessionId': id}).get('subagents'))[:300])
            tui.open(row(p)); tui.keys('W', pause=1.5); s = tui.screen(); tui.save('tui-runs-' + p); tui.keys('Escape')
            c('running', 'runs overlay names the subagent', 'look-around' in s.split('question')[0] or bool(re.search(r'(runs|subagents)[^\n]*\n(.*\n)*.*look-around', s)) and 'no subagents' not in s, trim(s))
        # -- ended by the person ------------------------------------------------
        rig.end(id); time.sleep(1.5)
        said = write(tui, 'SAY answer-2-kiwi')
        came = rig.has(id, 'answer-2-kiwi', 15); s = tui.screen()
        c('stopped', 'a message to an ended chat goes on', came, trim(s)); tui.save('tui-write-ended-' + p)
        c('stopped', 'or its refusal is shown, text kept', None if came else bool(re.search(r'fail|cannot|resume|stopped|ended', said, re.I)) and 'SAY answer-2-kiwi' in s, said.strip() + '\n' + trim(s))
        if came: rig.settled(id); rig.end(id); time.sleep(1.5)
        since = len(rig.requests()); tui.open(row(p)); tui.keys('Escape', pause=0.3); tui.keys('S', pause=3); toast = tui.screen().splitlines()[0]
        back = until(lambda: rig.row(id).get('mode') not in (None, 'stopped'), 20)
        c('stopped', 'S resumes it', back, toast + '\n' + trim(tui.screen()))
        print('   row after S:', {k: rig.row(id).get(k) for k in ('provider', 'mode', 'transport')})
        if back:
            rig.settled(id); rig.say(id, 'SAY answer-3-kiwi')
            c('stopped', 'after S it remembers the chat', rig.has(id, 'answer-3-kiwi', 40) and any('question-1-mango' in json.dumps(r) and 'answer-3-kiwi' in json.dumps(r) for r in rig.requests(since)) or stand_in and rig.has(id, 'answer-3-kiwi', 1), trim(tui.screen()) + str(rig.chat(id)[-3:]))
            rig.settled(id)
            if direct: return
            # -- paused: the hub was stopped in good order and started again ------
            rig.stop(60); up(rig); tui.wait('● connected', 30); time.sleep(3)
            print('   after a stop in good order:', rig.row(id).get('mode'), [r for r in json.dumps(rig.bus('sessionOpen.get', {})).split('{') if id[:8] in r][:2])
            tui.open(row(p)); c('paused', 'row says paused', 'paused' in tui.screen(), trim(tui.screen()))
            said = write(tui, 'SAY answer-4-kiwi'); came = rig.has(id, 'answer-4-kiwi', 20); s = tui.screen()
            c('paused', 'a message to a paused chat goes on', came, trim(s)); tui.save('tui-write-paused-' + p)
            if not came:
                c('paused', 'its refusal is shown, text kept', 'SAY answer-4-kiwi' in s, said.strip() + trim(s))
                try: print('   the same with resumePaused:', rig.bus('sessions.sendMessage', {'sessionId': id, 'text': 'SAY answer-5-kiwi', 'resumePaused': True}), rig.has(id, 'answer-5-kiwi', 40))
                except Refused as e: print('   the same with resumePaused:', e)
        # -- last, because the new session shares the folder and so the filter ---
        tui.open(row(p)); tui.keys('Space', 'H', pause=1.5); s = tui.screen(); tui.save('tui-handoff-' + p)
        c('running', 'handoff picker opens', 'hand off to' in s and 'codex' in s.lower(), trim(s))
        print('   targets:', [l.strip('│ ') for l in re.findall(r'hand off to[\s\S]*', s)[:1][0].splitlines()[1:12]] if 'hand off to' in s else None)
        since = len(rig.requests()); tui.type('codex', 0.4); tui.keys('Enter', pause=2)
        def asked(): return any('question-1-mango' in json.dumps(r) or 'handoff' in json.dumps(r).lower() for r in rig.requests(since) if 'gpt' in str(r.get('model')))
        c('running', 'handoff to Codex reaches it', bool(until(asked, 30)), trim(tui.screen()))
    finally:
        tui.close(); done(rig, 'apps_tui_act')


if __name__ == '__main__':
    try: main()
    finally: rig.close()
