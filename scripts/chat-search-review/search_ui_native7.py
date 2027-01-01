"""Which opened matches jump away, and what the app asks the engine then."""
import re
from search_ui_native import *
rig, ids = make('ui-native7'); app = App(rig)
def nums(s): return re.findall(r'(number\s?\d+x|walrus\w+)', s)[1:3]
def see(tag):
    seen = []
    for k in range(4): seen.append((nums(app.text('n7-%s-%d' % (tag, k), app.CHAT)) or [''])[0]); time.sleep(.8)
    print(tag, seen, flush=True)
try:
    for run in range(4):
        app.start(); q = ['number3100x', 'number2700x', 'number2400x', 'number3200x'][run]
        app.look(q, 1.6); app.keys('Return', pause=.6); see('fresh%d-%s' % (run, q)); app.close()
    app.start(); app.look('number2400x', 1.6); app.keys('Return', pause=3)
    for q in ('number2400x', 'number2401x'): app.look(q, 1.6); app.keys('Return', pause=.6); see('same-chat-' + q)
    app.keys('ctrl+f', pause=.6); app.keys('ctrl+a', pause=.1); app.type('number2900x', 1); app.keys('Return', pause=.8); see('ctrlf-2900')
finally: app.close(); rig.close()
