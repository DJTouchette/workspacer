#!/usr/bin/env python3
"""What the native app lets one do with a chat of each provider: subagent
view, board card, edits, @ mention, model page, handoff and provider switch,
the buttons under a message.   apps_native_act.py [provider...]"""
import sys
from apps_lib import *

who = sys.argv[1:] or ['claude', 'codex', 'copilot', 'antigravity', 'acp', 'pi']
rig = Rig('apps-nact-' + who[0])
SUB = {'claude': ('Agent', {'description': 'look-around', 'prompt': 'SAY subagent said plum', 'subagent_type': 'general-purpose'}),
       'copilot': ('task', {'description': 'look-around', 'prompt': 'SAY subagent said plum', 'agent_type': 'general-purpose', 'name': 'look-around'}),
       'acp': ('task', {'description': 'look-around', 'prompt': 'SAY subagent said plum', 'subagent_type': 'general'})}


def call(tool, **args): return 'CALL %s %s' % (tool, json.dumps(args))
def c(p, phase, what, ok, why=''): return check(p, phase, 'native ' + what, ok, why, p == 'antigravity')


def tell(p, id, *lines):
    word = 'Kiwi ' + 'one two three four five six seven eight nine'.split()[tell.n % 9]; tell.n += 1
    rig.say(id, '\n'.join(lines) + '\nSAY ' + word); rig.has(id, word); rig.settled(id)
tell.n = 0


def edit(p, path):
    if p == 'claude': return [call('Read', file_path=path), call('Edit', file_path=path, old_string='alpha', new_string='beta gamma')]
    if p == 'copilot': return [call('edit', path=path, old_str='alpha', new_str='beta gamma')]
    if p == 'acp': return [call('read', filePath=path), call('edit', filePath=path, oldString='alpha', newString='beta gamma')]
    if p == 'pi': return [call('edit', path=path, edits=[{'oldText': 'alpha', 'newText': 'beta gamma'}])]


def main():
    up(rig); ids = {}
    other = named(rig, 'copilot', 'SAY Something else', name='stoppedone'); rig.has(other, 'Something else'); rig.settled(other); rig.end(other)
    for p in who: ids[p] = named(rig, p, 'Hello mango\nSAY Kiwi zero'); rig.has(ids[p], 'Kiwi zero'); rig.settled(ids[p])
    app = Native(rig); app.start()
    try:
        for p in who:
            id = ids[p]
            app.row(row(p)); at = app.find('Hello', area=app.CHAT)
            if at: app.x('mousemove', at[0], at[1] + 12); time.sleep(0.8)
            app.shot('nact-buttons-' + p); print('   buttons under a message: see nact-buttons-%s.png' % p)
            if p in SUB:
                tell(p, id, call(SUB[p][0], **SUB[p][1])); app.row(row(p)); s = app.text(None, app.CHAT)
                time.sleep(3)  # Claude's works on in the background
                card = [(1190, y) for t, x, y in app.lines(None, app.CHAT) if 'general-purpose' in t and 'look-around' in t]
                if card: app.click(card[-1][0], card[-1][1]); time.sleep(1.5)
                s = app.text('nact-subagent-' + p, app.CHAT)
                c(p, 'running', "subagent's chat opens", bool(card) and len(re.findall('subagent said plum', s)) >= 3, s)
            path = rig.project + '/' + row(p) + '/fruit.txt'; open(path, 'w').write('alpha\n')
            if edit(p, path):
                tell(p, id, *edit(p, path)); app.row(row(p)); s = app.text('nact-edit-' + p, app.CHAT); last = s[s.rfind('SAY Kiwi'):]
                c(p, 'running', "an edit's row names the file and its lines", 'fruit' in last and '+1' in last, last)
            if p not in ('pi', 'claude'):  # Pi has no hub tools; Claude looks this one up first
                tell(p, id, call('publish_board', title='Fruit board', kind='report', summary='All fruit', html='<h2>Fruit</h2><p>Plum.</p>')); app.row(row(p)); s = app.text('nact-board-' + p, app.CHAT); last = s[s.rfind('SAY Kiwi'):]
                c(p, 'running', 'board card', 'Fruit board' in last and 'Open' in last, last)
            app.keys('Escape', 'i'); app.type('@stopped', 1.5); s = app.text('nact-mention-' + p, app.CHAT)
            c(p, 'running', '@ offers a stopped chat', bool(re.search(r'stoppedone.*Stopped', s)), s[-300:])
            app.keys('Escape', 'ctrl+l', 'ctrl+a', 'BackSpace', 'Escape', 'g m'); time.sleep(1); s = app.text('nact-model-' + p, app.CHAT)
            c(p, 'running', 'model can be changed', 'Applies to the session' in s, s[-250:])
            app.keys('Escape', 'g c'); app.row(row(p)); app.keys('Escape', 'g e'); time.sleep(1); s = app.text('nact-details-' + p, app.CHAT)
            c(p, 'running', 'details offer a handoff', 'Continue with' in s, s)
            c(p, 'running', 'details offer Start fresh', 'Start fresh' in s, s)
            if 'Continue with' in s:
                app.press('Continue with', area=app.CHAT); time.sleep(1.5); s = app.text(None, app.CHAT)
                print('   can go to:', [w for w in ('Claude', 'Codex', 'Copilot', 'Antigravity', 'OpenCode over ACP') if w in s[:s.find('This session')]])
                app.x('mousemove', 780, 600, 'click', '--repeat', 30, '--delay', 30, 5); time.sleep(0.6); app.press('Quick', area=app.CHAT)
                app.x('mousemove', 780, 600, 'click', '--repeat', 40, '--delay', 30, 4); time.sleep(0.8); app.click(1151, 108)
                ok = until(lambda: 'Handoff ready' in app.text(None, app.CHAT), 30, 1); s = app.text('nact-handoff-' + p, app.CHAT)
                briefs = sorted(__import__('glob').glob(rig.home + '/.workspacer/handoffs/*-%s.md' % id[:8]))
                brief = open(briefs[-1]).read() if briefs else ''
                c(p, 'running', 'handoff starts, its brief has the chat', bool(ok) and 'Hello mango' in brief and 'Kiwi' in brief, s + '\n' + brief[:300])
                app.keys('Escape', 'Escape', 'g c')
    finally:
        app.close(); done(rig, 'apps_native_act')


if __name__ == '__main__':
    try: main()
    finally: rig.close()
