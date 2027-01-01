"""The jump away, cause apart: opened again from the palette, or only found with Ctrl+F; with and without leaving the chat."""
import re
from search_ui_native import *
rig, ids = make('ui-native6'); app = App(rig)
def nums(s): return re.findall(r'(number\s?\d+x|walrus\w+)', s)[1:3]
def see(tag):
    seen = []
    for k in range(4): seen.append((nums(app.text('n6-%s-%d' % (tag, k), app.CHAT)) or [''])[0]); time.sleep(.8)
    print(tag, seen, flush=True)
try:
    app.start()
    app.look('walrusthirtythreehx', 1.6); app.keys('Return', pause=.6); see('first')
    app.keys('ctrl+f', pause=.4); app.keys('ctrl+a', pause=.1); app.type('number3100x', .5); app.keys('Return', pause=.8); see('ctrlf-3100')
    app.look('number2900x', 1.6); app.keys('Return', pause=.6); see('palette-2900')
    app.look('heron speaks', 1.6); app.keys('Return', pause=2); app.look('number2700x', 1.6); app.keys('Return', pause=.6); see('from-other-2700')
    app.look('heron speaks', 1.6); app.keys('Return', pause=2); app.look('number1500x', 1.6); app.keys('Return', pause=.6); see('from-other-1500')
    app.look('number2600x', 1.6); app.keys('Return', pause=.6); see('small-then-2600')
finally: app.close(); rig.close()
