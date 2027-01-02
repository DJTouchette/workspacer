"""wks-tui: a match stays while the agent writes; the reader's own scrolling wins; the end can be reached; leaving and coming back."""
from search_r2_ui_lib import *
rig, ids, tx = base('r2ui-tui2', n=1500); t = None
L = ids['long']; stop = False; n = 0
def writer():
    global n
    while not stop:
        try: rig2.settled(L, 20); rig2.say(L, 'TOOL echo work%d\nSAY newsaid%d %s' % (n, n, 'word ' * 60)); n += 1; rig2.has(L, 'newsaid%d' % n, 1)
        except Exception as e: print('writer', e); time.sleep(1)
        time.sleep(.3)
def tops(k=5, gap=1.0):
    out = []
    for _ in range(k): out.append((top_of(t.screen(), tx) or body(t.screen())[:1] or ['?'])[0]); time.sleep(gap)
    return out
try:
    rig.launch('claude', resume=L, cwd=rig.project + '/long'); time.sleep(3); rig.settled(L); rig.say(L, 'SAY resumed again'); print('resumed', rig.has(L, 'resumed again', 30)); tx2 = tx
    import copy; rig2 = copy.copy(rig); rig2.ws = None; rig2.connect()
    th = threading.Thread(target=writer, daemon=True); th.start(); time.sleep(3)
    t = T(rig, 150, 40); t.start()
    for q in ('number1200x', 'number700x', 'number333x', 'number45x', 'number1000x'):
        b = int(re.sub(r'\D', '', q)); t.look(q); t.go(1.5); w0 = n; r = tops(9); print(q, 'tops', r, 'turns written', n - w0, 'OK' if all(isinstance(x, int) and 0 <= x - b <= 2 for x in r) else 'MOVED', flush=True)
    t.save('tui2-live')
    # the reader scrolls: that holds
    for key, times in (('k', 3), ('j', 12), ('PageUp', 1)):
        t.look('number700x'); t.go(1.5)
        for _ in range(times): t.keys(key, pause=.05)
        time.sleep(.2); r = tops(8); print('after', key, times, r, 'HOLDS' if len(set(r)) == 1 else 'MOVED', flush=True)
    t.keys('G', pause=.5); s = t.screen(); time.sleep(3); s2 = t.screen(); print('end', re.findall(r'newsaid\d+|work\d+', s)[-1:], re.findall(r'newsaid\d+|work\d+', s2)[-1:], n)
    # G while the match is still on its way
    for d in (.05, .3): t.look('number1300x'); t.keys('Enter', pause=d); t.keys('G', pause=.1); time.sleep(3); print('G %.2f after Enter ->' % d, top_of(t.screen(), tx) or body(t.screen())[-2:], flush=True)
    # to another chat and back, by the list
    t.look('number900x'); t.go(1.5); a = tops(1); t.look('heron speaks'); s = t.go(1.5); print('other', 'heron' in s); t.look('number900x'); t.go(1.5); print('back again', a, tops(3))
    # a message that is streaming
    stop = True; th.join(30); rig.settled(L); rig.say(L, 'SLOW 14\nSAY ' + 'alpha ' * 30 + 'quetzal ' + 'omega ' * 90 + 'thelast'); time.sleep(6)
    for k in range(3):
        t.look('quetzal', 1.2); hits = [l[34:110].strip() for l in t.list.splitlines()[4:7] if 'quetzal' in l]; s = t.go(.8); print('stream', k, hits[:3], 'shown', 'quetzal' in '\n'.join(body(s))); r = ['quetzal' in '\n'.join(body(t.screen()))] ; time.sleep(3); r.append('quetzal' in '\n'.join(body(t.screen()))); print('   ', r, flush=True)
    t.save('tui2-stream'); rig.settled(L); time.sleep(1); print('after end', 'quetzal' in t.screen()); t.keys('G', pause=.5); print('last', 'thelast' in t.screen())
finally:
    stop = True; 
    if t: t.close()
    rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
