"""claude|codex: kill -9 while a delete runs: afterwards the chat is either in History and in search, or in neither. Then: fork, delete the source, restart."""
from search_r2_life_lib import *
p = sys.argv[1]; rig = Rig('r2life-killdel-' + p)
def new(w): i = rig.launch(p, 'ask%s\nSAY %s ok' % (w, w)); rig.has(i, w + ' ok', 40); rig.settled(i); return i
def listed(i): return any(s['sessionId'] == i for s in rig.bus('sessions.history', {})['sessions'])
try:
    rig.start()
    for k, lag in enumerate((0, .002, .005, .01, .02, .04, .08, .2)):
        w = 'kdel' + 'abcdefgh'[k]; i = new(w); rig.end(i, 10); time.sleep(.6); out = []
        t = threading.Thread(target=lambda: out.append(rig.tried(lambda: rig.http('POST', '/sessions/%s/forget' % i)))); t.start(); time.sleep(lag); rig.kill(); t.join(); rig.start(); time.sleep(1)
        s = [(len(hits(rig, w, i)[0]), listed(i))]; time.sleep(13); s.append((len(hits(rig, w, i)[0]), listed(i))); rig.restart(); time.sleep(1); s.append((len(hits(rig, w, i)[0]), listed(i)))
        print('   lag %.3f reply %s (hits, in History): %s' % (lag, str(out)[:60], s), flush=True)
        if any(bool(a) != b for a, b in s) or (out and isinstance(out[0], tuple) and out[0][0] == 200 and any(a for a, _ in s)): bad('kill at %s: %s %s' % (lag, out, s))
    a = new('source'); r = rig.bus('launch.fork', {'sessionId': a})['sessionId']; rig.settled(r); time.sleep(1); turn(rig, r, 'branch'); rig.end(a, 10); print('   delete source', rig.http('POST', '/sessions/%s/forget' % a)[0])
    for name, do in (('now', lambda: 0), ('killed', lambda: (rig.kill(), rig.start())), ('ended', lambda: rig.end(r, 10)), ('restarted', lambda: (rig.stop(), rig.start(), time.sleep(12)))):
        do(); see(rig, 'fork of a deleted chat, ' + name, [r], [('source', r), ('saidbranch', r)], [('source', a)])
finally: over(rig)
