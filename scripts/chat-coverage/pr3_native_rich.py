#!/usr/bin/env python3
"""The chat of pr3_apps_same.py in the native app, in a window tall enough for
all of it: new, in the window left open over `kill -9`, stopped, in a fresh
window after a restart, read anew from the provider's file, and with that gone.
Then a subagent's chat each time, find, and a search hit in a chat that is not
imported yet.   pr3_native_rich.py <claude|codex>"""
import difflib
from pr3_apps_same import *

W, H = 2350, 2300  # wider than tall, else the sidebar folds up
WORDS = ['question-%d-mango' % n for n in (3, 4, 5, 6, 7, 9)] + ['answer-%d-kiwi' % n for n in (2, 3, 4, 5, 9)] + ['changed-file']
pages = {}


def window():
    app = Native(rig, W, H); app.SIDE, app.CHAT, app.ALL = (0, 0, 325, H), (325, 20, W - 325, H - 20), (0, 0, W, H)
    return app


def name(phase, what=''): return 'pr3-rich-%s-%s%s' % (p, re.sub(r'\W', '-', phase), what)


def see(app, phase, id):
    app.row(row(p), 20); time.sleep(1.5); said = app.text(name(phase), app.CHAT); flat = said.replace(' ', '')
    missing = [w for w in WORDS if w not in flat]
    check(p, phase, 'native chat has it all', not missing, '%s missing\n%s' % (missing, said)); pages[phase] = said.splitlines()
    first = next(iter(pages)); print('      like the first look: %.3f' % difflib.SequenceMatcher(None, '\n'.join(pages[first]), said).ratio())
    for l in difflib.unified_diff(pages[first], pages[phase], lineterm='', n=0):
        if l[:1] in '+-' and l[1:].strip() and l[:3] not in ('+++', '---'): print('      ', l[:150])
    said = app.child(r'general-purpose . look|codex .{1,3}inner') or ('no card', ''); app.shot(name(phase, '-sub'))
    for where, t in zip(('in its card', 'by itself'), said):
        flat = t.replace(' ', ''); check(p, phase, "native: the subagent's chat " + where, ('77-date' in flat or 'Run' in flat and where == 'by itself') and bool(re.search(r'^inner-answer-pear', flat, re.M)), t)
    app.keys('Escape', 'Escape', 'g c')


def main():
    id = build(); app = window(); app.start()
    try:
        see(app, 'running', id); rig.restart(); rig.settled(id); time.sleep(5); see(app, 'window left open', id)
        rig.end(id); time.sleep(1.5); see(app, 'stopped', id)
        rig.restart(); app.quit(); app.launch(); time.sleep(1); see(app, 'fresh window', id)
        rig.stop(); lose(*OURS); up(rig); time.sleep(4)
        app.keys('Escape', 'ctrl+k'); app.type('oops-fig', 3); s = app.text(name('not imported', '-search')); hit = app.find('oops', -1)
        check(p, 'not imported', 'native search finds it', bool(re.search(r'oops', s.split('oops', 1)[-1])), s)
        app.keys('Down', 'Return', pause=1.5); s = app.text(name('not imported', '-jumped'), app.CHAT); check(p, 'not imported', 'the hit opens the chat', 'answer-2-kiwi' in s.replace(' ', ''), s)
        app.keys('Escape', 'Escape', 'g c'); see(app, 'imported', id)
        app.keys('Escape', 'g h', pause=1.5); print('   history:', [l for l in app.text(name('imported', '-history'), app.CHAT).splitlines() if re.search('saved|chats|again', l)])
        rig.stop(); lose(*THEIRS); up(rig); time.sleep(4); app.keys('Escape', 'g c'); see(app, 'files gone', id)
        app.row(row(p)); app.keys('ctrl+f'); app.type('oops-fig', 1.5); s = app.text(name('files gone', '-find'), app.CHAT); check(p, 'files gone', 'native find', bool(re.search(r'of ?\d', s)), s[:300]); app.keys('Escape')
    finally: app.close(); done(rig, 'pr3_native_rich')


if __name__ == '__main__':
    try: main()
    finally: rig.close()
