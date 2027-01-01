"""Second run of both terminal findings, and restart."""
import re
from search_ui_tui import *
rig, ids = make('ui-tui6'); t = None
try:
    t = T(rig, 150, 40); t.start()
    t.look('walrusthirtythreehx'); t.go(3); t.look('number90x'); s1 = t.go(.15); time.sleep(3); s2 = t.screen(); print('after esc', 'number90x' in s1, 'number90x' in s2); t.save('tui6-after-esc')
    t.look('otter', nth=2); s = t.go(2); print('third otter (300 back) opens at', re.findall(r'number\d+x', s)[:3]); t.save('tui6-otter3')
    rig.restart(); time.sleep(5)
    for q in ('walrusfivehx', 'lemur reports'): t.look(q, 2); s = t.go(3); print('restart', q, near(s, q.split()[0])[:2])
    for w in ('wal', 'rusten', 'hx'): pass
    for _ in range(4): t.keys('Escape', pause=.05)
    t.keys(LEAD, '/', pause=.1)
    for w in ('wal', 'rusfi', 'fteenhx'): t.type(w, .12)
    time.sleep(1); print('fast', near(t.screen(), 'marker'))
finally:
    if t: t.close()
    rig.close()
