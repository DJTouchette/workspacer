"""A second match, far back, in a chat that is open: does it stay?  Also right after a start.  search_ui_native8.py <tag>"""
from search_ui_native import *; import re
tag = sys.argv[1]; rig, ids = make('ui-native8-' + tag); app = App(rig)
def nums(s): return re.findall(r'(number\s?\d+x|walrus\w+)', s)[1:3]
def see(what, n=4):
    seen = []
    for k in range(n): seen.append((nums(app.text('n8-%s-%s-%d' % (tag, what, k), app.CHAT)) or [''])[0]); time.sleep(.7)
    print(tag, what, seen, flush=True)
try:
    app.start(); app.look('number2400x', 1.6); app.keys('Return', pause=.6); see('first-2400'); time.sleep(1)
    for q in ('number2900x', 'number1500x', 'number3100x'): app.look(q, 1.6); app.keys('Return', pause=.6); see('open-' + q)
finally: app.close(); rig.close()
