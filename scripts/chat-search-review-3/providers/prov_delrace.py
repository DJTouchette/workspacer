"""prov_delrace.py <kind> [tries]: delete and resume of one stopped session at nearly the same moment: delete 0 to 80 ms after the resume, or the
resume 0 to 200 ms after the delete, with searches, reads and imports meanwhile. Refused resume and delete 200: the chat must be gone from search,
reading, History and the file. Resumed: search must say what the chat says. All of it again after kill -9, and nothing may come back by an import."""
from search_life_lib import *
import threading, random, collections
p, _, tr = sys.argv[1].partition(':'); N = int(sys.argv[2]) if len(sys.argv) > 2 else 64; more = {'transport': tr} if tr else {}
rig = Rig('delrace-' + p + tr); rnd = random.Random(int(os.environ.get('SEED', 1))); how, dead, runs = collections.Counter(), [], []
def mine(): r = Rig.__new__(Rig); r.__dict__ = dict(rig.__dict__, ws=None, calls=0); r.connect(); return r
def state(i, w):
    c = sqlite3.connect('file:%s/data/chats.db?mode=ro' % rig.root, uri=True, timeout=20); n = c.execute('select count(*) from chats where session_id=?', (i,)).fetchone()[0]; c.close()
    return dict(found=sum(h['session_id'] == i for h in find(rig, w)[0]), says=sum(w in str(t) for k, t in rig.chat(i) if k in ('user_message', 'assistant_text')), file=n, history=bool(named(rig, i)[1]))
def verify(when):
    for i, w, n in dead:
        x = state(i, w)
        if any(x.values()): fail('%s: try %d: DELETED and there: %s' % (when, n, x))
    for i, w, n in runs:
        x = state(i, w)
        if x['found'] != min(3, x['says']) or not x['history']: fail('%s: try %d, resumed: %s' % (when, n, x))
try:
    rig.start(); n = 0
    while n < N:
        batch = []
        for k in range(8): w = 'emu' + ''.join('bcdfghjklm'[int(c)] for c in '%03d' % (n + k)); batch.append((w, rig.launch(p, 'ask %s\nSAY %s said' % (w, w), **more)))
        for w, i in batch: rig.has(i, w + ' said'); rig.settled(i)
        time.sleep(.5); [rig.end(i, 15) for w, i in batch]
        for w, i in batch:
            first = n % 3 == 2 and 'WITHIN' not in os.environ; wait = rnd.random() * (.2 if first else float(os.environ.get('WITHIN', .08))); out = {}; gate = threading.Barrier(3)
            def resume(): r = mine(); gate.wait(); time.sleep(wait if first else 0); out['resume'] = r.tried(lambda: r.launch(p, 'again\nSAY once more', resume=i, **more))
            def delete():
                r = mine(); gate.wait(); time.sleep(0 if first else wait)
                for _ in range(8):
                    out['delete'] = r.http('POST', '/sessions/%s/forget' % i)[0]
                    if out['delete'] != 409: break
                    time.sleep(.02)
            def look():
                r = mine(); gate.wait()
                for _ in range(10): find(r, w); r.http('GET', '/sessions/%s/conversation' % i); r.http('POST', '/chats/import')
            ts = [threading.Thread(target=f) for f in (resume, delete, look)]; [t.start() for t in ts]; [t.join(90) for t in ts]
            if any(t.is_alive() for t in ts): fail('try %d hangs' % n); stuck(rig)
            refused = str(out.get('resume')).startswith('REFUSED'); how['%s: delete %s, resume %s' % ('delete first' if first else 'resume first', out.get('delete'), str(out['resume'])[:110] if refused else 'ok')] += 1
            if out.get('delete') == 200 and refused: dead.append((i, w, n))
            elif not refused: rig.has(i, 'once more', 15) or fail('try %d: resumed, no answer: %s' % (n, rig.row(i).get('mode'))); runs.append((i, w, n))
            n += 1
        time.sleep(1); verify('at once'); [rig.end(i, 15) for i, w, k in runs if rig.row(i).get('mode') not in ('stopped', None)]
    verify('ended'); rig.kill(); rig.start(); verify('killed'); rig.http('POST', '/chats/import'); time.sleep(6); verify('import'); rig.stop(); rig.start(); o.until_indexed(rig, 30); verify('restarted')
    for k, v in sorted(how.items()): print('   %3d  %s' % (v, k))
    print('   deleted for good %d, resumed %d' % (len(dead), len(runs)))
finally: over(rig)
