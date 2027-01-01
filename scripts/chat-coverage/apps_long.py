#!/usr/bin/env python3
"""A long chat in both apps: opened after a restart, can one get back to its
first message, and does find see it?   apps_long.py [provider...]"""
import sys
from apps_lib import *

who = sys.argv[1:] or ['pi', 'claude']
TURNS = int(os.environ.get('COV_TURNS', 90))
rig = Rig('apps-long')


def main():
    up(rig); ids = {}
    for p in who:
        ids[p] = named(rig, p, 'Question first mango\nTOOL printf "%s%s" Plum first\nSAY Kiwi first'); rig.has(ids[p], 'Kiwi first'); rig.settled(ids[p])
        for n in range(TURNS):
            rig.say(ids[p], 'Question %d again\nTOOL seq %d %d\nSAY Answer %d %s' % (n, n, n + 30, n, 'lorem ipsum dolor ' * 20)); rig.has(ids[p], 'Answer %d ' % n, 40)
            rig.settled(ids[p])
        print('  ', p, len(rig.items(ids[p])), 'items')
        rig.end(ids[p])
    rig.kill(); up(rig)
    for p in who:
        tui = Tui(rig, 150, 60).start()
        try:
            tui.open(row(p))
            for _ in range(12):  # at the top one more step up reads what came before
                if 'first mango' in tui.screen(): break
                tui.type('99999k'); tui.keys('k', pause=1)
            s = tui.screen(); tui.save('tui-long-' + p)
            check(p, 'stopped+up', 'tui long chat: back to the first message', 'first mango' in s, trim(s))
        finally: tui.close()
        app = Native(rig); app.start()
        try:
            app.row(row(p)); app.keys('ctrl+f'); app.type('first mango', 2); s = app.text('native-long-find-' + p, app.CHAT); app.keys('Escape')
            check(p, 'stopped+up', 'native long chat: find sees the first message', re.search(r'1 ?of ?1\b', s) is not None, s)
            app.keys('Escape')
            def top():
                app.x('mousemove', 780, 400, 'click', '--repeat', 200, '--delay', 4, 4); time.sleep(0.4)
                return 'first mango' in app.text(None, app.CHAT)
            ok = until(top, 60, 0.1); s = app.text('native-long-top-' + p, app.CHAT)
            check(p, 'stopped+up', 'native long chat: back to the first message', ok, s)
        finally: app.close()
    done(rig, 'apps_long')


if __name__ == '__main__':
    try: main()
    finally: rig.close()
