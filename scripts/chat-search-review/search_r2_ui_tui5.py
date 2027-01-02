"""wks-tui: a match near the edge of what is read, while hundreds of items come; the reader some lines off it; the hub gone and back; a landing left before it is there."""
from search_r2_ui_lib import *
rig, ids, tx = base('r2ui-tui5' + ''.join(sys.argv[1:]), n=3000); t = None; L = ids['long']; n = 0
def turns(k):
    global n
    for _ in range(k): rig.settled(L, 20); rig.say(L, '%s\nSAY newsaid%d' % ('\n'.join('TOOL echo w%d' % j for j in range(4)), n)); rig.has(L, 'newsaid%d' % n, 20); n += 1
top = lambda: (top_of(t.screen(), tx) or body(t.screen())[:2] or ['?'])[0]
try:
    rig.launch('claude', resume=L, cwd=rig.project + '/long'); time.sleep(3); rig.settled(L); rig.say(L, 'SAY resumed again'); rig.has(L, 'resumed again', 30)
    t = T(rig, 150, 40); t.start()
    for b, keys in ((380, 0), (340, 4)):
        t.look('number%dx' % b); t.go(2)
        for _ in range(keys): t.keys('j', pause=.05)
        r = [top()]; i0 = len(o.chat_items(rig, '/sessions/%s/conversation' % L))
        for _ in range(4): turns(5); time.sleep(.6); r.append(top())
        print('match', b, 'moved by', keys, r, 'items more', len(o.chat_items(rig, '/sessions/%s/conversation' % L)) - i0, flush=True)
    t.look('number2500x'); t.go(3); print('before restart', top()); rig.restart(hard=True); r = []
    for _ in range(6): time.sleep(1.5); r.append(top())
    print('hub killed and back', r, flush=True); t.save('tui5-back')
    t.look('number2500x'); t.go(3); t.look('heron speaks'); t.go(2); t.look('number2800x'); t.keys('Enter', pause=.02); t.keys('Escape', pause=1.5); s = t.screen(); print('left at once: still in the list', 'dashboard' in s); t.look('number50x'); t.go(3); print('then 50', top())
finally:
    if t: t.close()
    rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
