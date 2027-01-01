#!/usr/bin/env python3
"""The native app's window left open over `kill -9` while Claude's subagent,
workflow and background command are at work (Codex: a subagent): their cards,
the subagent's chat, the log; later stopped, in a fresh window, and with the
provider's files gone.   pr3_native_tasks.py <claude|codex>"""
import sys
from apps_lib import *
from rig import HERE

p = (sys.argv + ['claude'])[1]; p = p if p == 'codex' else 'claude'; rig = Rig('%s-%s' % (os.path.basename(sys.argv[0])[:-3], '-'.join(sys.argv[1:]))); W, H = 1950, 1900  # wider than tall, else the sidebar folds up
INNER = 'inner-question-lemon\nTOOL echo $((70+7))-date\nSLOW %d\nSAY inner-answer-pear ' + ' '.join('nn%02d' % i for i in range(20)) + ' inner-end-fig'
SUB = {'claude': lambda s: 'CALL Agent ' + json.dumps({'description': 'look-around', 'prompt': INNER % s, 'subagent_type': 'general-purpose', 'run_in_background': True}),
       'codex': lambda s: 'OWN\nCALL spawn_agent ' + json.dumps({'message': INNER % s})}[p]
FLOW = """export const meta = {name: 'fruit-flow', description: 'Looks at fruit', phases: [{title: 'Peel'}]}
phase('Peel')
const said = await agent('flow-question-lime\\nTOOL echo $((80+8))-flow\\nSLOW 20\\nSAY flow-answer-plum', {label: 'peeler', phase: 'Peel'})
return said"""


def main():
    rig.fake = subprocess.Popen(['python3', HERE + '/agents_model.py', str(rig.model), rig.log])
    up(rig); id = named(rig, p, 'question-1-mango\nSAY answer-1-kiwi', name='walnut'); rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    app = Native(rig, W, H); app.SIDE, app.CHAT, app.ALL = (0, 0, 325, H), (325, 20, W - 325, H - 20), (0, 0, W, H); app.start()
    n = [0]
    def see(phase, ended=True):
        n[0] += 1; tag = 'pr3-tasks-%s-%d-%s' % (p, n[0], re.sub(r'\W', '-', phase)); app.row('walnut', 20); time.sleep(2); s = app.text(tag, app.CHAT); side = app.text(None, app.SIDE)
        print('--', phase, '| sidebar:', side.replace('\n', ' / ')[-300:])
        for who, r in (('engine', rig.row(id)), ('hub', rig.bus('sessions.snapshot', {'sessionId': id}))): print('   %s:' % who, r.get('mode'), [(k.get('status'), k.get('tokens')) for k in r.get('subagents') or []], [(t.get('taskType'), t.get('status')) for t in r.get('background_task_list') or r.get('backgroundTaskList') or []])
        if ended: check(p, phase, 'nothing is shown as running', not re.search(r'Running|running|Working|working', s + side), [l for l in (s + side).splitlines() if 'unning' in l or 'orking' in l])
        said = app.child(r'general-purpose . look|codex .{1,3}inner') or ('no card', ''); app.shot(tag + '-sub')
        for where, t in zip(('in its card', 'by itself'), said):
            flat = t.replace(' ', ''); check(p, phase, "the subagent's chat %s%s" % (where, ', whole' if ended else ''), ('77-date' in flat or 'Run' in flat and where == 'by itself') and (not ended or flat.count('inner-end-fig') >= 2 and bool(re.search(r'^inner-answer-pear', flat, re.M))), t)
        return tag
    try:
        rig.say(id, 'question-2-mango\n' + SUB(25) + ('\nCALL Workflow %s\nCALL Bash %s' % (json.dumps({'script': FLOW}), json.dumps({'command': 'for i in $(seq 1 30); do echo tick-$i; sleep 1; done; echo ticks-over', 'run_in_background': True, 'description': 'ticks'})) if p == 'claude' else '') + '\nSAY answer-2-kiwi')
        rig.has(id, 'answer-2-kiwi', 60); see('at work', False)
        # The subagent's own chat is on the screen as the engine dies.
        rig.kill(); time.sleep(2); up(rig); app.shot('pr3-tasks-%s-sub-open-over-kill' % p); time.sleep(32); rig.settled(id)
        s = app.text('pr3-tasks-%s-sub-open-later' % p, app.CHAT); flat = s.replace(' ', ''); check(p, 'killed+up', "the subagent's chat left open goes on to its end", flat.count('inner-end-fig') == 2, s)
        app.keys('Escape', 'Escape', 'g c'); see('left open over kill')
        app.keys('Escape', 'Escape', 'g c'); rig.end(id); time.sleep(2); see('stopped')
        rig.restart(); app.quit(); app.launch(); time.sleep(2); see('fresh window')
        rig.stop()
        for d in ('/.claude/projects', '/.codex/sessions'):
            if os.path.exists(rig.home + d): shutil.move(rig.home + d, rig.root + '/gone' + d.replace('/', '_'))
        up(rig); time.sleep(4); app.quit(); app.launch(); time.sleep(2); see('files gone')
    finally: app.close(); done(rig, 'pr3_native_tasks')


if __name__ == '__main__':
    try: main()
    finally: rig.close()
