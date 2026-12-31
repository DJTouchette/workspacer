#!/usr/bin/env python3
"""A model that calls every turn's tool `call_0`, as some local ones do, behind
the real agents: are all calls saved, and does the terminal app show them?
  apps_same_id.py [provider...]"""
import sys
from apps_lib import *
from rig import HERE

who = sys.argv[1:] or ['pi', 'copilot', 'opencode', 'acp', 'codex', 'claude']
rig = Rig('apps-same-id')


def main():
    model = open(HERE + '/fake_model.py').read()
    same = re.sub(r"'(call|toolu)_%08d' % \w+", r"'\1_0'", model)
    assert same != model, 'fake_model.py names its calls in another way'
    open(rig.root + '/same_id.py', 'w').write(same)
    rig.fake = subprocess.Popen(['python3', rig.root + '/same_id.py', str(rig.model), rig.log])
    up(rig)
    for p in who:
        id = named(rig, p, 'question-1-mango\nTOOL echo $((1000+1))-ran\nSAY answer-1-kiwi')
        rig.has(id, 'answer-1-kiwi'); rig.settled(id)
        rig.say(id, 'question-2-mango\nTOOL echo $((1000+2))-ran\nSAY answer-2-kiwi')
        rig.has(id, 'answer-2-kiwi'); rig.settled(id)
        tools = [(i['kind'], i.get('id') or i.get('tool_use_id'), str(i.get('content') or i.get('input'))[:60]) for i in rig.items(id) if 'tool' in i['kind']]
        text = json.dumps(tools)
        check(p, 'running', 'same id: engine has both calls', text.count('tool_use"') == 2 and '1001-ran' in text and '1002-ran' in text, text)
        print('  ', text)
        tui = Tui(rig, 150, 60).start()
        try:
            tui.open(row(p)); s = tui.screen(); tui.save('tui-same-id-' + p)
            check(p, 'running', 'same id: tui shows both calls', '1001-ran' in s and '1002-ran' in s, trim(s))
        finally: tui.close()
        app = Native(rig); app.start()
        try:
            app.row(row(p)); s = app.text('native-same-id-' + p, app.CHAT)
            calls = [(x, y) for l, x, y in app.lines(None, app.CHAT) if 'echo' in l and '-ran' in l and 'TOOL' not in l]
            for x, y in reversed(calls[-2:]): app.click(x + 60, y)
            s = app.text('native-same-id-open-' + p, app.CHAT)
            check(p, 'running', 'same id: native shows both calls', len(calls) == 2 and '1001-ran' in s and '1002-ran' in s, '%s\n%s' % (calls, s))
        finally: app.close()
        rig.end(id)
    done(rig, 'apps_same_id')


if __name__ == '__main__':
    try: main()
    finally: rig.close()
