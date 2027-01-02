"""wks-native: one character typed in the palette; the end of the list for `a`; old client on the shapes of a long chat kept wide and switched away."""
from search_r2_ui_lib import *
rig = Rig('r2ui-native2'); app = App(rig, name='nat2')
try:
    rig.start(); id = rig.launch('codex', 'SAY begin'); rig.has(id, 'begin', 30)
    for x in ('\u732b is here', 'I \u2764 it'): rig.settled(id); rig.say(id, 'SAY ' + x); rig.has(id, x[:6], 20)
    rig.settled(id); time.sleep(1); app.start()
    def typed(q):
        app.keys('Escape', pause=.2); app.keys('ctrl+k', pause=.6)
        cmd = [x for c in q for x in ('key', '--delay', '150', 'U%04x' % ord(c))]
        subprocess.run(['xdotool', *cmd], env=app.env); time.sleep(3); app.shot('nat2-%x' % ord(q[0])); return [l for l in app.text().splitlines() if re.search('here|it project|Type at', l)]
    for q in ('\u732b', '\u2764\ufe0f', '\u732b'): print(repr(q), typed(q))
    for q in ('a', 'z', 'q', '#'):
        app.look(q); s = app.text('nat2-' + str(ord(q))); first = 'Type at least' in s
        app.x('mousemove', 620, 560)
        for _ in range(40): app.x('click', 5)
        time.sleep(.8); s = app.text('nat2-%d-end' % ord(q)); print(repr(q), 'notice at once', first, 'at the end of the list', 'Type at least' in s, flush=True)
finally: app.close(); rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
