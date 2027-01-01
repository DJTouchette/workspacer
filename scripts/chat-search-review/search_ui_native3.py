import sys, re
from search_ui_native import *
rig, ids = make('ui-native3'); app = App(rig)
def nums(s): return re.findall(r'(number\s?\d+x|walrus\w+)', s)[:5]
try:
    app.start()
    for q in ('walrustwentyfivehx', 'walrusthirtythreehx'):
        app.look(q, 1.6); app.keys('Return', pause=1)
        for k in range(6): print(q, k, nums(app.text('n3-' + q, app.CHAT)), flush=True); time.sleep(1.5)
    # again in the chat now open, after leaving to another chat
    app.look('heron speaks', 1.6); app.keys('Return', pause=2)
    for q in ('number2000x', 'walrusthirtythreehx', 'number90x'): app.look(q, 1.6); app.keys('Return', pause=4); print('again', q, nums(app.text('n3b-' + q, app.CHAT)), flush=True)
    # typing on, and straight to Enter
    app.keys('Escape', pause=.2); app.keys('ctrl+k', pause=.4)
    for c in ('wal', 'rus', 'fifteenhx'): app.type(c, .05)
    time.sleep(1.5); print('fast', app.text('n3-fast')[:0] or [l for l in app.text('n3-fast').splitlines() if 'marker' in l])
    for q in ('strasse', 'common filler'): app.look(q, 2); app.shot('n3-' + q.replace(' ', '_')); print(q, [l for l in app.text(None).splitlines() if 'more' in l.lower() or 'match' in l.lower()][:6])
    rig.restart(); time.sleep(6)
    for q in ('walrusfivehx', 'lemur reports'): app.look(q, 3); app.keys('Return', pause=4); s = app.text('n3r-' + q.replace(' ', '_'), app.CHAT); print('restart', q, nums(s), 'Back to parent' in s)
    rig.bus('sessions.forget', {'sessionId': ids['live']}); 
finally: app.close(); rig.close()
