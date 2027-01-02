"""claude|codex: how long words said outside are missing, asked every 0.25 s, with and without `incomplete`."""
from search_r2_life_lib import *
p = sys.argv[1]; rig = Rig('r2life-lag-' + p)
try:
    rig.start(); x = rig.launch(p, 'start\nSAY begun here'); rig.has(x, 'begun', 40); rig.settled(x); rig.end(x, 10); f = file_of(rig, p, 'begun here')
    for k in range(4):
        w = 'lag' + 'abcd'[k] * 2; res = {}
        def go():
            while 'said' not in res or (not res.get('found') and time.time() - res['said'] < 15):
                h, inc = hits(rig, w, x); t = time.time()
                if h: res.setdefault('found', t)
                elif 'said' in res: res.setdefault('inc', []).append(bool(inc))
                time.sleep(.25)
        t = threading.Thread(target=go); t.start(); outside(rig, p, f, 'x\nSAY %s' % w); res['said'] = time.time(); t.join()
        print('   found %.1f s after the CLI ended; searches without it %d, with incomplete %d' % (res.get('found', 9e9) - res['said'], len(res.get('inc', [])), sum(res.get('inc', []))), flush=True)
finally: over(rig)
