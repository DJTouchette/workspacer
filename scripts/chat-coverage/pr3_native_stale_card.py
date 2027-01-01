#!/usr/bin/env python3
"""The native window is left open while the engine is killed and started again
and Claude's subagent ends: does its card, and the session's row, get to
"Completed" as the hub's row does?
  pr3_native_stale_card.py [nokill: for comparison] [flow: with a workflow and a background command] [chat: the subagent's chat is open]"""
import sys
from pr3_native_tasks import *
COVER = ('\nCALL Workflow %s\nCALL Bash %s' % (json.dumps({'script': FLOW}), json.dumps({'command': 'sleep 30', 'run_in_background': True, 'description': 'ticks'}))) if 'flow' in sys.argv else ''


def go():
    rig.fake = subprocess.Popen(['python3', HERE + '/agents_model.py', str(rig.model), rig.log])
    up(rig); id = named(rig, 'claude', 'SAY answer-1-kiwi', name='walnut'); rig.has(id, 'answer-1-kiwi'); rig.settled(id); app = Native(rig); app.start()
    try:
        rig.say(id, 'question-2-mango\n' + SUB(25) + COVER + '\nSAY answer-2-kiwi'); rig.has(id, 'answer-2-kiwi', 60); t = time.time(); app.row('walnut'); time.sleep(2)
        if 'chat' in sys.argv: print('opened:', bool(app.child('general-purpose . look')))
        down = float(os.environ.get('COV_DOWN', 2)); print('before:', [(k.get('status'), k.get('startedAt')) for k in rig.bus('sessions.snapshot', {'sessionId': id})['subagents']])
        if 'nokill' not in sys.argv: rig.kill(); time.sleep(down); up(rig)
        last = None
        while time.time() - t < 75 + down:
            h = rig.bus('sessions.snapshot', {'sessionId': id}); side = app.text(None, app.SIDE); now = ('hub', h.get('mode'), [(k.get('status'), k.get('startedAt')) for k in h.get('subagents') or []], 'window', re.findall('Agents working|Tasks running|Working|Completed|Finished|Responding', side))
            if now != last: print('%5.1f s' % (time.time() - t), now, flush=True); last = now
            time.sleep(1)
        check('claude', 'killed+up', 'window: the finished subagent is not at work', 'orking' not in side, side); app.shot('pr3-stale-card')
    finally: app.close(); done(rig, 'pr3_native_stale_card')


if __name__ == '__main__':
    try: go()
    finally: rig.close()
