#!/usr/bin/env python3
"""A background command's output (sessions.taskOutput) while it runs, after a
kill, after it ended, when the session is stopped and with Claude's files gone."""
from apps_lib import *
rig = Rig('pr3-task-output-' + os.path.basename(BIN)); up(rig)


def see(phase, want):
    row = rig.bus('sessions.snapshot', {'sessionId': id}); tasks = [t for t in row.get('background_task_list') or [] if t.get('taskType') == 'local_bash' or 'ticks' in str(t)]
    try: out = rig.bus('sessions.taskOutput', {'sessionId': id, 'taskId': tid}); said = str(out.get('text') or out.get('content') or out)
    except Refused as e: said = str(e)
    print('   ', phase, [(t['id'] == tid, t['status']) for t in tasks], repr(said[-120:])); check('claude', phase, 'background output has ' + want, want in said, said)


try:
    id = rig.launch('claude', 'SAY answer-1-kiwi'); rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    rig.say(id, 'q2\nCALL Bash %s\nSAY answer-2-kiwi' % json.dumps({'command': 'for i in $(seq 1 15); do echo tick-$i; sleep 1; done; echo ticks-over', 'run_in_background': True, 'description': 'ticks'})); rig.has(id, 'answer-2-kiwi'); time.sleep(3)
    tid = rig.row(id)['background_task_list'][0]['id']; see('running', 'tick-3')
    rig.kill(); time.sleep(1); up(rig); time.sleep(2); see('killed+up', 'tick-5'); time.sleep(14); see('finished', 'ticks-over')
    rig.restart(); time.sleep(3); see('ended+restart', 'ticks-over')
    rig.end(id); time.sleep(1); see('stopped', 'ticks-over')
    rig.stop(); shutil.move(rig.home + '/.claude/projects', rig.root + '/gone'); up(rig); time.sleep(3); see('files gone', 'ticks-over')
finally: done(rig, 'pr3_task_output'); rig.close()
