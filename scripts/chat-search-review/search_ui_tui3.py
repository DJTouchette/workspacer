from search_ui_tui import *
import re
rig, ids = make('ui-tui3', subagent=False)
def top(s):
    m = [re.search(r'(number\d+x|walrus\w+)', l[30:]) for l in s.splitlines()[3:]]; m = [x.group(1) for x in m if x]; return m[:1] + m[-1:]
try:
    bad = 0
    for k in range(6):
        t = T(rig, 150, 40, name='t%d' % k); t.start()
        t.look('walrusthirtythreehx' if k % 2 else 'number2000x'); t.go(3)
        q = ['number1200x', 'number500x', 'number90x', 'number1500x', 'number333x', 'number800x'][k]
        t.look(q); t.keys('Enter', pause=0); seen = []
        for _ in range(12): s = t.screen(); seen.append(top(s)); time.sleep(.12)
        ok = bool(near(t.screen(), q)); bad += not ok; print(k, q, 'OK' if ok else 'WRONG', [x for i, x in enumerate(seen) if i == 0 or x != seen[i-1]], flush=True); t.close()
    print('wrong', bad, 'of 6')
finally:
    try: t.close()
    except Exception: pass
    rig.close()
