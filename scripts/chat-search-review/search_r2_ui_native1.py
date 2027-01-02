"""wks-native, M3: matches far back one after the other; then the same while the agent writes.  search_r2_ui_native1.py <tag> [live]"""
from search_r2_ui_lib import *
tag = sys.argv[1]; rig, ids, tx = base('r2ui-native1' + tag); L = ids['long']; app = App(rig, name="n1"+tag); random.seed(tag); stop = False; n = 0; S_ = len(tx)
def nums(s): return [int(x) for x in re.findall(r'number\s?(\d+)x', s)]
def see(what, back, k=4, gap=1.0, extra=0):
    seen = []
    for i in range(k):
        s = app.text('n1-%s' % tag, app.CHAT); v = nums(s); seen.append((v[:1] + v[-1:]) if v else s.replace('\n', '|')[:60]); last = v; time.sleep(gap)
    ok = last and min(last) - 3 <= back <= max(last) + 3; m = re.search(r'\d+ of \d+', s)
    print(tag, what, back, 'OK' if ok else 'WRONG', seen, m and m[0], [l for l in s.splitlines() if 'too far' in l or 'not found' in l or 'could not' in l], flush=True); return ok
def writer():
    global n
    while not stop:
        try: rig2.settled(L, 20); rig2.say(L, 'TOOL echo work%d\nSAY newsaid%d %s' % (n, n, 'word ' * 60)); n += 1; rig2.has(L, 'newsaid%d' % n, 1)
        except Exception as e: print('writer', e); time.sleep(1)
        time.sleep(.3)
def open_(b): app.look('number%dx' % b, 1.6); app.keys('Return', pause=.8)
try:
    bad = []
    if len(sys.argv) < 3:
        for run in range(2):
            app.start() if not run else None
            for b in [2400, 2900, 1500, 3100] if not run else [random.randrange(2000, 3390) for _ in range(4)] + [1999, 2010, 3300, 70]: open_(b); bad.append(not see('open', b))
        app.close()
        for b in (2450, 3200, 2100): app = App(rig, name="n1"+tag); app.start(); open_(b); bad.append(not see('fresh', b, 5)); app.close()
        app = App(rig, name="n1"+tag); app.start()
        for q in ('otter', 'beaver', 'lynx paw'):
            for nth, b in enumerate(backs(rig, L, tx, q)):
                app.look(q, 1.6)
                for _ in range(nth): app.keys('Down', pause=.1)
                app.keys('Return', pause=2.5); bad.append(not see('%s %d' % (q, nth), b, 2))
        open_(2700); see('before leaving', 2700, 1); app.look('heron speaks', 1.6); app.keys('Return', pause=2); print('other', 'heron' in app.text(None, app.CHAT)); open_(2300); see('from another chat', 2300); 
    else:
        rig.launch('claude', resume=L, cwd=rig.project + '/long'); time.sleep(3); rig.settled(L); rig.say(L, 'SAY resumed again'); print('resumed', rig.has(L, 'resumed again', 30))
        import copy; rig2 = copy.copy(rig); rig2.ws = None; rig2.connect(); th = threading.Thread(target=writer, daemon=True); th.start(); app.start()
        for b in (2500, 700, 3100, 45): w = n; open_(b); bad.append(not see('live', b, 9)); print('   turns', n - w)
        app.x('mousemove', 700, 500); 
        for _ in range(8): app.x('click', 4)
        time.sleep(1); see('wheel up', 45, 6)
        for _ in range(200): app.x('click', 5)
        time.sleep(1); print('end', [l for l in app.text('n1-end', app.CHAT).splitlines() if 'newsaid' in l][-2:], n)
        time.sleep(3); print('end +3s', [l for l in app.text('n1-end', app.CHAT).splitlines() if 'newsaid' in l][-2:], n)
        open_(2950); see('again', 2950, 2); rig2b = n; rig.bus('sessions.history', {'limit': 1}); stop = True; th.join(30)
        rig.settled(L); rig.say(L, 'SLOW 20\nSAY ' + 'alpha ' * 30 + 'quetzal ' + 'omega ' * 90 + 'thelast'); time.sleep(5)
        for k in range(2): app.look('quetzal', 1.6, 'n1-stream-list'); app.keys('Return', pause=1.5); s = app.text('n1-stream%d' % k, app.CHAT); print('stream', k, 'quetzal' in s.replace('quetzal\n', '', 1), re.search(r'\d+ of \d+', s), flush=True)
        time.sleep(14); s = app.text('n1-stream-after', app.CHAT); print('after', s.count('quetzal'), 'thelast' in s)
        rig.end(L); time.sleep(2); open_(2600); see('stopped again', 2600, 4)
    print('wrong', sum(bad), 'of', len(bad))
finally:
    stop = True
    try: app.close()
    except Exception as e: print(e)
    rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
