#!/usr/bin/env python3
"""Juno's catch-up with running summaries off (no model runs), and the files
she says a thread edited: its own tools make one file and change another.
juno_files.py [provider ...]"""
from juno_common import *

rig = JunoRig('juno-files', config=config(summaries=False))
check = Checks('files')


def digest(provider, phase, id, made, n):
    before = len(rig.requests()); got = juno.catch_up(id); member = got['members'][0]; files = member.get('files')
    c = lambda what, run: check(phase, provider + ': ' + what, run)
    c('digest without a model', lambda: (got.get('mechanical') and len(rig.requests()) == before, ''))
    # The last request is only cut at a length; the requests are the user's own, oldest first.
    c('requests, task, last reply', lambda: ([re.findall(r'question-(\d+)', r) for r in got['requests']] == [[str(i)] for i in range(1, n + 1)] and 'question-1-' in got.get('task', '') and member.get('lastReply') == 'answer-%d-kiwi' % n, json.dumps(got)[:600]))
    for tool, name in made: c('the file of its tool ' + tool, lambda: (name in (files or []), 'files %s' % files))


def main():
    global juno
    rig.start(); juno = Juno(rig); rig.settled(juno.id)
    b = juno.briefing(); check('running', 'the briefing says summaries are off', lambda: (b['summariesOn'] is False, ''))
    for provider in sys.argv[1:] or ['claude', 'codex', 'copilot', 'opencode', 'pi', 'acp']:
        new, old = 'new-%s.txt' % provider, 'old-%s.txt' % provider; open(rig.project + '/' + old, 'w').write('a\n')
        made, lines = [], []
        # Read first: some CLIs refuse to change a file they have not read.
        for (tool, line), name in zip(edits(provider, rig.project + '/' + new, rig.project + '/' + old), (new, old)): made.append((tool, name)); lines.append(line)
        look = {'claude': 'CALL Read {"file_path": "%s"}', 'opencode': 'CALL read {"filePath": "%s"}', 'acp': 'CALL read {"filePath": "%s"}'}.get(provider)
        id = rig.launch(provider, ask(1, lines[0])); rig.has(id, 'answer-1-kiwi', 90); rig.settled(id); time.sleep(0.5)
        rig.say(id, ask(2, *([look % (rig.project + '/' + old)] if look else []), lines[1])); rig.has(id, 'answer-2-kiwi', 90); rig.settled(id); time.sleep(0.5)
        there = [os.path.exists(rig.project + '/' + new), open(rig.project + '/' + old).read()]
        check('running', provider + ': (the tools did it)', lambda: (there == [True, 'b\n'], '%s %s' % (there, [(i['name'], str(i['input'])[:160]) for i in rig.items(id) if i['kind'] == 'tool_use'])))
        digest(provider, 'running', id, made, 2)
        rig.end(id); time.sleep(1); digest(provider, 'stopped', id, made, 2)
        threads.append((provider, id, made))
    time.sleep(2); rig.kill(); rig.start(); time.sleep(1)
    for provider, id, made in threads: digest(provider, 'stopped+up', id, made, 2)
    c = lambda what, run: check('stopped+up', what, run)
    c('no summary model ran at all', lambda: (not summaries(rig), ''))


threads = []
if __name__ == '__main__':
    try: main()
    finally: check.done(rig.root + '/juno.json'); rig.close()
