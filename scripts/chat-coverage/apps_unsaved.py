#!/usr/bin/env python3
"""chats.db cannot be opened: do the apps say that chats are not being saved?
Then it can again: is the notice gone?   apps_unsaved.py"""
from apps_lib import *

LOST = re.compile(r'saved chats|not (being )?saved|are lost')
rig = Rig('apps-unsaved')


def main():
    db = rig.root + '/data/chats.db'; os.makedirs(db)  # a folder in its place
    up(rig); id = named(rig, 'copilot', 'SAY Kiwi one'); rig.has(id, 'Kiwi one'); rig.settled(id)
    print('   hub says:', rig.bus('sessionOpen.get', {}).get('chatsProblem'))
    tui = Tui(rig, 150, 45).start()
    try:
        s = tui.screen(); tui.open(row('copilot')); s += tui.screen(); tui.save('tui-unsaved')
        check('copilot', 'running', 'tui says chats are not being saved', bool(LOST.search(s)), trim(s))
        app = Native(rig); app.start()
        try:
            s = app.text('native-unsaved'); check('copilot', 'running', 'native says chats are not being saved', bool(LOST.search(s)), s)
            rig.kill(); os.rmdir(db); up(rig); time.sleep(5)
            s = app.text('native-saved-again'); check('copilot', 'killed+up', 'native notice is gone once they are saved', not bool(LOST.search(s)), s)
            check('copilot', 'killed+up', 'the chat from before is there', 'Kiwi one' in json.dumps(rig.items(id)), rig.items(id))
        finally: app.close()
    finally: tui.close()
    done(rig, 'apps_unsaved')


if __name__ == '__main__':
    try: main()
    finally: rig.close()
