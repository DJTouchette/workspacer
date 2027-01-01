"""Second match after Esc (leave chat) against staying in the chat; a later message that quotes an earlier one."""
import re
from search_ui_tui import *
rig, ids = make('ui-tui5', subagent=False); t = None
def body(s): return [x.group(1) for x in (re.search(r'(number\d+x|walrus\w+)', l[30:]) for l in s.splitlines()[3:]) if x]
try:
    for stay in (False, True):
        for k, (q1, q2) in enumerate((('number2000x', 'number1200x'), ('number2000x', 'number800x'), ('walrusthirtythreehx', 'number333x'))):
            t = T(rig, 150, 40, name='t%d%d' % (stay, k)); t.start(); t.look(q1); t.go(3)
            if stay: t.keys(LEAD, '/', pause=.2); t.type(q2, 1); t.list = t.screen()
            else: t.look(q2)
            s0 = t.go(.15); s = (time.sleep(3), t.screen())[1]; print('stay' if stay else 'esc ', q1, q2, 'listed', q2 in t.list, 'first', body(s0)[:2], 'then', body(s)[:2], flush=True)
            if not stay and k == 1: t.save('tui5-after-esc')
            t.close()
    live = ids['live']
    for x in ['crane lift at noon'] + ['gap%d' % n for n in range(12)] + ['you said crane lift at noon but no'] + ['end%d' % n for n in range(12)]:
        rig.settled(live); rig.say(live, 'SAY ' + x); rig.has(live, x, 20)
    rig.settled(live); time.sleep(1); o.until_indexed(rig, 15)
    t = T(rig, 150, 40, name='q'); t.start(); t.look('crane'); L_ = [l[34:110].strip() for l in t.list.splitlines()[4:8]]; print(L_)
    for n in range(3): t.look('crane', nth=n); s = t.go(1.5); print(n, [l[34:80].strip(' │') for l in s.splitlines()[3:12] if l[34:].strip(' │')])
finally:
    if t: t.close()
    rig.close()
