"""prov_race.py <provider[:transport]> [rounds]: stop, resume with a message, search, import of all, read and (every 4th round) delete of one
session, all let go at the same moment. Nothing may hang; the chat must have each answered message once and in order, and be found; after a
delete that was not followed by a resume, nothing is found."""
from search_life_lib import *
import threading, random, collections
p, _, tr = sys.argv[1].partition(':'); R = int(sys.argv[2]) if len(sys.argv) > 2 else 16; more = {'transport': tr} if tr else {}
rig = Rig('race-' + p + tr); rnd = random.Random(5); said = []; stat = collections.Counter(); slowest = 0
def W(n): return 'gnu' + ''.join('bcdfghjklm'[int(c)] for c in '%03d' % n)
def msg(n): return 'ask %s\n%sSAY %s said' % (W(n), 'CHILD c%d 0 kid%s\n' % (n, W(n)) if p == 'claude' else '', W(n))
def mine(): r = Rig.__new__(Rig); r.__dict__ = dict(rig.__dict__, ws=None, calls=0); return r
def order(i): return [re.search('gnu[b-m]{3}', str(t)).group(0) for k, t in rig.chat(i) if k == 'assistant_text' and 'gnu' in str(t)]
try:
    rig.start(); i = rig.launch(p, msg(0), **more); rig.has(i, W(0) + ' said'); rig.settled(i); said = [0]
    for n in range(1, R + 1):
        out, gate = {}, threading.Barrier(7); dele = n % 4 == 0
        def job(name, f, wait=0):
            def run():
                r = mine(); r.connect(); gate.wait(); time.sleep(wait); t = time.time()
                try: out[name] = f(r)
                except Exception as e: out[name] = '%s %s' % (type(e).__name__, str(e)[:120])
                out[name + ' s'] = time.time() - t
            t = threading.Thread(target=run); t.start(); return t
        def resume(r):
            for _ in range(60):
                try: return 'ok' if (r.launch(p, msg(n), resume=i, **more)) else 'no'
                except Refused as e:
                    if 'already' not in str(e) and 'live' not in str(e) and 'ending' not in str(e): raise
                    time.sleep(.15)
            return 'gave up'
        def delete(r):
            for _ in range(200):
                st, d = r.http('POST', '/sessions/%s/forget' % i)
                if st != 409: return st
                time.sleep(.02)
            return st
        ts = [job('end', lambda r: r.end(i, 15)), job('resume', resume, rnd.random() * .5), job('search', lambda r: [find(r, W(rnd.choice(said or [0]))) for _ in range(4)] and 1), job('search2', lambda r: [find(r, 'kidgnu') for _ in range(4)] and 1, .1),
              job('import', lambda r: r.http('POST', '/chats/import')[0]), job('read', lambda r: [r.chat(i) for _ in range(5)] and 1, rnd.random() * .3), job('delete' if dele else 'read2', delete if dele else lambda r: r.chat(i) and 1, rnd.random() * .6)]
        [t.join(90) for t in ts]
        if any(t.is_alive() for t in ts): fail('round %d: hangs: %s' % (n, out)); stuck(rig); break
        slowest = max([slowest] + [v for k, v in out.items() if k.endswith(' s')]); stat['resume ' + str(out['resume'])[:60]] += 1
        ran = out['resume'] == 'ok'; got = ran and rig.has(i, W(n) + ' said', 25); rig.settled(i, 20); mode = rig.row(i).get('mode')
        if dele: stat['delete %s, resume %s' % (out['delete'], ran)] += 1
        if got: said.append(n)
        elif ran and mode not in ('stopped', None): print('   round %d: resumed, no answer, %s: %s' % (n, mode, out), flush=True)
        time.sleep(.5); has = order(i); want = [W(m) for m in said]
        if dele and out['delete'] == 200:
            k = len(has)
            if has not in (want[len(want) - k:] if k else [], []): fail('round %d: after the delete %s' % (n, has))
            old = [w for w in want if w not in has and any(h['session_id'] == i for h in find(rig, w)[0])]
            if old: fail('round %d: deleted and found: %s (chat %s)' % (n, old, has))
            said = [m for m in said if W(m) in has]
            if not got:
                i = rig.launch(p, msg(900 + n), **more) if not has else i
                if not has: rig.has(i, W(900 + n) + ' said'); said = [900 + n]; rig.settled(i)
        elif has != want: fail('round %d: chat %s, not %s; %s' % (n, has, want, out)); said = [m for m in said if W(m) in has]
        for m in said[-3:]: strict(rig, 'round %d' % n, W(m)); (find(rig, W(m))[0] or fail('round %d: %s not found' % (n, W(m))))
        if rig.row(i).get('mode') in ('stopped', None): again = rig.tried(lambda: rig.launch(p, None, resume=i, **more)); time.sleep(1.5); rig.settled(i)
    print('  ', dict(stat), 'slowest call %.1f s' % slowest)
finally: over(rig)
