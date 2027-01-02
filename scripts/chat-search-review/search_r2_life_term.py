"""A Claude chat in the terminal, stopped, then continued outside: one single search right after the CLI ended, over 5 s after any other search. And one that runs: words in its transcript vs found."""
from search_r2_life_lib import *
rig = Rig('r2life-term' + os.environ.get('TAG', ''))
try:
    rig.start(); x = {}
    for t in ('pty', 'stream'): i = x[t] = rig.launch('claude', 'start\nSAY begun%s' % t, transport=t); rig.has(i, 'begun' + t, 40); rig.settled(i); rig.end(i, 10)
    for k in range(4):
        for t, i in x.items():
            w = 'term%s%s' % (t, 'abcd'[k]); f = file_of(rig, 'claude', 'begun' + t); time.sleep(6.5); outside(rig, 'claude', f, 'x\nSAY ' + w); t0 = time.time(); got = []
            while time.time() - t0 < 8:
                h, inc = hits(rig, w, i); got.append((round(time.time() - t0, 2), len(h), bool(inc)))
                if h: break
                time.sleep(.1)
            print('   stopped %-6s first search %s, found at %s s; mode %s' % (t, got[0], got[-1][0], rig.row(i).get('mode')), flush=True)
    i = rig.launch('claude', 'go\nSAY begunrun', transport='pty'); rig.has(i, 'begunrun', 40); rig.settled(i); f = file_of(rig, 'claude', 'begunrun')
    for k in range(5):
        w = 'run' + 'abcde'[k] * 2; rig.say(i, 'hello\nSAY ' + w); t0 = time.time(); inf = found = None; miss = 0
        while time.time() - t0 < 15 and not found:
            said = [l for l in open(f) if '"assistant"' in l and w in l]
            if said and not inf: inf = time.time()
            if inf:
                h, inc = hits(rig, w, i)
                if any(h_['kind'] == 'assistant' for h_ in h): found = time.time()
                elif not inc: miss += 1
            time.sleep(.05)
        print('   running: found %.2f s after it was in the transcript, %d silent misses' % ((found or 9e9) - (inf or 0), miss), flush=True); rig.settled(i)
finally: over(rig)
