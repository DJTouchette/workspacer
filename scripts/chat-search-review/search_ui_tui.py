"""wks-tui: <leader>/ finds and opens at the message."""
import sys
from search_ui_lib import *; from apps_lib import Tui, trim
LEAD = os.environ.get('LEAD', 'Space')
class T(Tui):
    def look(self, q, wait=.9, nth=0):
        for _ in range(4): self.keys('Escape', pause=.06)
        self.keys(LEAD, '/', pause=.15); self.type(q, wait)
        self.list = self.screen()
        for _ in range(nth): self.keys('Down', pause=.06)
    def go(self, wait=1.2): self.keys('Enter', pause=wait); return self.screen()
def near(screen, w):
    ls = screen.splitlines(); return [(n, l.strip(' │┃')[:110].strip()) for n, l in enumerate(ls) if w in l]
if __name__ == '__main__':
    rig, ids = make('ui-tui')
    t = T(rig, 150, 40)
    try:
        t.start(); t.look('walrus'); print(trim(t.list)[:1800]); t.save('tui-list')
        for q, n in [('walrustenx', 0), ('walrusfivehx', 0), ('walrusfifteenhx', 0), ('walrustwentyfivehx', 0), ('walrusthirtythreehx', 0), ('number1200x', 0), ('otter', 0), ('otter', 1), ('otter', 2), ('lemur reports', 0), ('heron speaks', 0), ('heron speaks', 1)]:
            t.look(q, nth=n); s = t.go(3 if 'thirty' in q or 'twenty' in q else 1.5); print(q, n, near(t.list, q.split()[0])[1:4], '->', near(s, q.split()[0]), s.splitlines()[-1].strip()[:90], flush=True); t.save('tui-%s-%d' % (q.replace(' ', '_'), n))
        print(trim(s)[:1500])
    finally: t.close(); rig.close()
