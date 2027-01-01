"""prov_delrace.py <provider[:transport]> [rounds] [search]: one session that just ended is deleted and resumed at nearly the same moment (the delete 0 to
1 s after the resume). When the delete says 200 and no session runs under the id afterwards, its chat must be gone: from search, from
reading, from chats.db; now and after a restart."""
from search_life_lib import *
import threading, random
p, _, tr = sys.argv[1].partition(':'); R = int(sys.argv[2]) if len(sys.argv) > 2 else 12; SEARCH = 'search' in sys.argv; more = {'transport': tr} if tr else {}
rig = Rig('delrace-' + p + tr); rnd = random.Random(int(os.environ.get('SEED', 1))); left = []; kept = []
def mine(): r = Rig.__new__(Rig); r.__dict__ = dict(rig.__dict__, ws=None, calls=0); r.connect(); return r
def there(i, w): return [bool([h for h in find(rig, w)[0] if h['session_id'] == i]), len(rig.chat(i)), sqlite3.connect('file:%s/data/chats.db?mode=ro' % rig.root, uri=True).execute('select count(*) from items where chat in (select id from chats where session_id=?)' % () if 0 else 'select count(*) from chats where session_id=?', (i,)).fetchone()[0], bool(named(rig, i)[1])]
try:
    rig.start()
    for n in range(R):
        w = 'emu' + ''.join('bcdfghjklm'[int(c)] for c in '%02d' % n); i = rig.launch(p, 'ask %s\nSAY %s said' % (w, w), **more); rig.has(i, w + ' said'); rig.settled(i); time.sleep(.6); rig.end(i, 15)
        out = {}; wait = rnd.random() * float(os.environ.get('WITHIN', .15 if n % 2 else 1.2)); gate = threading.Barrier(3)
        def resume():
            r = mine(); gate.wait(); t = time.time()
            out['resume'] = r.tried(lambda: r.launch(p, 'again\nSAY once more', resume=i, **more)); out['rs'] = round(time.time() - t, 2)
        def delete():
            r = mine(); gate.wait(); time.sleep(wait); t = time.time(); tries = 0
            while True:
                st, d = r.http('POST', '/sessions/%s/forget' % i); tries += 1
                if st != 409 or tries > 20: break
                time.sleep(.03)
            out['delete'] = (st, str(d)[:80], tries); out['ds'] = round(time.time() - t, 2)
        def look():
            r = mine(); gate.wait()
            for _ in range(12): (find(r, w) if 'search' in sys.argv else None, r.http('GET', '/sessions/%s/conversation' % i) if 'read' in sys.argv else None, r.http('POST', '/chats/import') if 'import' in sys.argv else None, time.sleep(.01))
        ts = [threading.Thread(target=f) for f in (resume, delete, look)]; [t.start() for t in ts]; [t.join(90) for t in ts]
        time.sleep(2.5); row = rig.row(i); mode = row.get('mode'); x = there(i, w)
        print('   %2d delete %.2f s after: %s %s; resume: %s %s; now mode %s; found %s, %d items read, %d chats in the file, in History %s' % (n, wait, out['delete'], out['ds'], str(out['resume'])[:330], out['rs'], mode, *x), flush=True)
        if out['delete'][0] == 200 and mode in (None, 'stopped') and (x[0] or x[1]): fail('round %d: DELETED and still there: %s' % (n, x)); left.append((i, w))
        if mode not in (None, 'stopped'): rig.end(i, 15); kept.append((i, w))
    rig.stop(); rig.start(); o.until_indexed(rig, 30)
    for i, w in left: print('   after a restart', w, there(i, w), named(rig, i))
finally: over(rig)
