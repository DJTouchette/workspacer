#!/usr/bin/env python3
"""What the native app shows of each provider's chat and lets one do with it:
running, across `kill -9` of the engine with the window left open, stopped,
in a window opened later; find, search, History, and a message to a stopped or
paused chat. The screen is read with OCR.   apps_native_chat.py [provider...]"""
import sys
from apps_lib import *

who = sys.argv[1:] or PROVIDERS
rig = Rig('apps-native-' + who[0])
ids = {}
NUMBER = ['', 'one', 'two', 'three', 'four', 'five', 'six']


def ask(n): return 'Question %s mango\nTOOL printf "%%s%%s" Plum %s\nSAY Kiwi %s' % ((NUMBER[n],) * 3)
def c(p, phase, what, ok, why=''): return check(p, phase, 'native ' + what, ok, why, p == 'antigravity')


def counted(app, n, name=None):
    said = app.text(name, app.CHAT); low = said.lower()
    return (low.count('mango'), low.count('kiwi')) == (n, 2 * n), said


def shown(app, p, n, phase):
    app.row(row(p)); said = [None]
    def good(): ok, said[0] = counted(app, n); return ok
    ok = until(good, 8, 0.5); app.shot('native-%s-%s' % (p, phase.replace('+', '-').replace(' ', '-')))
    c(p, phase, 'chat whole, nothing twice (%d turns)' % n, ok, said[0])


def last_tool(app, p, n, phase):
    """Opens the last tool call: its output is not in the question."""
    rows = [(t, x, y) for t, x, y in app.lines(None, app.CHAT) if re.search(r'printf|Run command|Run |Bash|bash|shell|exec', t) and 'TOOL' not in t]
    if not rows: return c(p, phase, 'tool call is there', False, app.text(None, app.CHAT))
    t, x, y = rows[-1]; app.click(x + 60, y); said = app.text('native-tool-%s-%s' % (p, phase.replace('+', '-')), app.CHAT)
    c(p, phase, 'tool output opens', ('Plum' + NUMBER[n]) in said.replace(' ', ''), said)
    c(p, phase, 'tool call names its command', re.search(r'printf', t) or len(re.findall(r'printf', said)) > n, t + '\n' + said)
    app.click(x + 60, y)


def write(app, p, text):
    app.row(row(p)); before = app.text(None, app.CHAT).strip().splitlines()[-2:]
    app.keys('Escape', 'i'); app.type(text); app.keys('ctrl+Return', pause=2)
    return before


def main():
    up(rig)
    for p in who: ids[p] = named(rig, p, ask(1))
    for p in who: rig.has(ids[p], 'Kiwi one'); rig.settled(ids[p])
    app = Native(rig); app.start()
    try:
        for p in who: shown(app, p, 1, 'running'); last_tool(app, p, 1, 'running')
        for p in who:  # typed in the window itself
            write(app, p, 'Question two mango'); app.keys('Escape')
        for p in who: rig.has(ids[p], 'echo: Question two mango') and rig.settled(ids[p])
        for p in who:
            app.row(row(p)); said = app.text('native-%s-typed' % p, app.CHAT)
            c(p, 'running', 'message typed in the window', said.lower().count('two mango') == 2, said)
        rig.kill(); time.sleep(1); up(rig); time.sleep(4)
        for p in who: rig.say(ids[p], ask(3))
        for p in who: rig.has(ids[p], 'Kiwi three') and rig.settled(ids[p])
        def three(app, p, phase):
            app.row(row(p)); said, want = ['', ''], (1, 2, 1, 2)
            def count(s): return tuple(s.lower().count(w) for w in ('question one mango', 'two mango', 'three mango', 'kiwi three'))
            def good(): said[0] = app.text(None, app.CHAT); return count(said[0]) == want
            ok = until(good, 8, 0.5); app.shot('native-%s-%s' % (p, phase.replace('+', '-').replace(' ', '-')))
            if not ok:  # an opened tool call may leave no room for all of it
                app.x('mousemove', 780, 400, 'click', '--repeat', 15, '--delay', 40, 4); time.sleep(1); said[1] = app.text(None, app.CHAT)
                ok = tuple(map(max, count(said[0]), count(said[1]))) == want
            c(p, phase, 'chat whole, nothing twice (3 turns)', ok, '\n====\n'.join(said))
        for p in who: three(app, p, 'killed+up')
        for p in who: app.row(row(p)); last_tool(app, p, 3, 'killed+up')
        for p in who: rig.end(ids[p])
        time.sleep(1)
        for p in who:
            three(app, p, 'stopped')
            app.keys('ctrl+f'); app.type('Kiwi three', 1.2); s = app.text(None, app.CHAT); app.keys('Escape')
            c(p, 'stopped', 'find in chat', re.search(r'of 2\b', s), s)
        app.keys('Escape', 'ctrl+k'); app.type('Kiwi three', 2.5); s = app.text('native-search'); app.keys('Escape')
        for p in who: c(p, 'stopped', 'search over chats (Ctrl+K)', len(re.findall(r'Kiwi.*' + re.escape(row(p)), s)) >= 1, s)
        rig.kill(); up(rig); time.sleep(4)
        for p in who: three(app, p, 'stopped+up')
        app.quit(); app.launch(); time.sleep(1)
        for p in who: three(app, p, 'fresh window')
        app.keys('Escape', 'g h'); time.sleep(1.5)  # it searches names, folders, providers and models, not what was said
        app.type('row', 1.5); s = app.text('native-history-names', app.CHAT)
        c('+'.join(who), 'stopped+up', 'History finds a chat by its name', all(row(p) in s for p in who), s)
        app.keys('Escape', 'Escape', 'g c')
        for p in who:
            foot = write(app, p, 'SAY Kiwi four'); came = rig.has(ids[p], 'Kiwi four', 15)
            said = app.text('native-%s-write-ended' % p, app.CHAT)
            c(p, 'stopped+up', 'a message to an ended chat goes on', came, '%s\n%s' % (foot, said))
            print('   composer said:', foot)
        paused = [p for p in who if rig.row(ids[p]).get('mode') != 'stopped']
        if paused:
            for p in paused: rig.settled(ids[p])
            rig.stop(60); up(rig); time.sleep(5)
            for p in paused:
                foot = write(app, p, 'SAY Kiwi five'); came = rig.has(ids[p], 'Kiwi five', 20)
                c(p, 'paused', 'a message to a paused chat goes on', came, '%s\n%s' % (foot, app.text('native-%s-write-paused' % p, app.CHAT)))
    finally:
        app.close(); done(rig, 'apps_native_chat')


if __name__ == '__main__':
    try: main()
    finally: rig.close()
