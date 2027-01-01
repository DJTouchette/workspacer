"""Does a match thousands back stay on the screen?"""
import re
from search_ui_native import *
rig, ids = make('ui-native5'); app = App(rig)
def nums(s): return re.findall(r'(number\s?\d+x|walrus\w+)', s)[1:3]
try:
    for run in range(2):
        app.start()
        for q in ('walrusthirtythreehx', 'number3100x', 'number2800x', 'number2300x', 'number2010x', 'walrusfifteenhx'):
            app.look(q, 1.6); app.keys('Return', pause=.6); seen = []
            for k in range(5): seen.append((nums(app.text('n5-%d-%s-%d' % (run, q, k), app.CHAT)) or [''])[0]); time.sleep(.8)
            print(run, q, seen, flush=True)
        app.close()
finally:
    try: app.close()
    except Exception: pass
    rig.close()
