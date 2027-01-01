import sys, re
from search_ui_native import *
rig, ids = make('ui-native2'); app = App(rig)
try:
    app.start()
    for q, n in [('walrustenx', 0), ('number500x', 0), ('walrustwentyfivehx', 0), ('walrusthirtythreehx', 0), ('otter', 0), ('otter', 1), ('otter', 2), ('lemur reports', 0), ('heron speaks', 0), ('number1200x', 0)]:
        app.look(q, 1.6); nm = 'n2-%s-%d' % (q.replace(' ', '_'), n); app.shot(nm + '-list')
        for _ in range(n): app.keys('Down', pause=.1)
        app.keys('Return', pause=2.5); s = app.text(nm, app.CHAT); print(q, n, '->', [l for l in s.splitlines() if len(l) > 4][:14], flush=True)
finally: app.close(); rig.close()
