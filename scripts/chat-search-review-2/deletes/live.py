#!/usr/bin/env python3
"""The app is used while the file is written anew: agents answer, chats are opened, sent to, resumed, deleted, searched.
How long does each wait, and is anything lost?   live.py ENGINE HOME [reader|second|killlast|stoplast]
HOME: indexed, big (400+ MB). `reader`: another sqlite holds a read transaction; `second`: a second engine is on the folder."""
import uuid, collections
from breaklib import *
def main():
    engine, base, *more = sys.argv[1:]; more = more[0] if more else ''
    home = os.path.abspath(base) + '-live%d' % os.getpid(); env = copy(base, home); rng = random.Random(1)
    before = digest(home); got = [] if os.environ.get('SOUND') else damage(home, 'search_index', 'leaf', 30, 'random', rng)   # SOUND=1: nothing is damaged, stop after 25 s
    e = Engine(engine, home, env); t0 = time.time(); stop = threading.Event(); lat = collections.defaultdict(list)
    two = Engine(engine, home, env) if more == 'second' else None
    def timed(name, f):
        t = time.time()
        try: r = f()
        except Exception as x: r = ('EXC', repr(x))
        lat[name].append((round(time.time() - t, 2), round(t - t0, 1), r[0] if isinstance(r, tuple) else r)); return r
    agents = [(bench.LIVE[i % 5], str(uuid.uuid4())) for i in range(5)]
    for p, s in agents: bench.spawn(e, p, s, 'starts')
    sent = collections.defaultdict(list)
    def talk():
        n = 0
        while not stop.is_set():
            n += 1
            for p, s in agents:
                if e.get('/sessions/' + s)[1].get('mode') == 'input':
                    m = 'said%sn%d' % (p, n); r = timed('send', lambda: e.get('/sessions/%s/message' % s, {'text': m + ' please'}))
                    if r[0] == 200: sent[s].append(m)
            stop.wait(.3)
    def use():
        ids = [r[0] for r in db(home).execute("SELECT session_id FROM chats WHERE agent_id='' ORDER BY updated_at DESC LIMIT 40 OFFSET 20")]; n = 0
        while not stop.is_set():
            n += 1
            timed('open', lambda: e.get('/sessions/%s/conversation?limit=200' % ids[n % 20])); timed('search', lambda: e.get('/search?q=session')); timed('history', lambda: e.get('/history?limit=50')); stop.wait(.15)
    def rare():        # every 8 s, and without a pause while the file is written anew
        q = lambda w: [r[0] for r in db(home).execute("SELECT session_id FROM chats WHERE agent_id='' AND provider%s'copilot' ORDER BY updated_at LIMIT 200" % w)]
        ids, cop = q('<>'), q('='); last = 0
        while not stop.is_set():
            if time.time() - last < (.3 if vac[1] and time.time() - t0 - vac[1] < 1.5 else 8): time.sleep(.05); continue
            last = time.time(); s = ids.pop(); deleted.append(s); timed('delete', lambda: e.get('/sessions/%s/forget' % s, {}))
            if cop: s = cop.pop(0); timed('resume', lambda: bench.spawn(e, 'copilot', s, 'resumed here', True)); resumed.append(s)
            new = str(uuid.uuid4()); timed('new agent', lambda: bench.spawn(e, 'pi', new, 'brandnew'))
    hold = None
    if more == 'reader':
        hold = sqlite3.connect(home + '/data/chats.db', isolation_level=None, check_same_thread=False); hold.execute('BEGIN'); hold.execute('SELECT COUNT(*) FROM chats').fetchone()
    vac = [None, None]; deleted, resumed = [], []
    threads = [threading.Thread(target=f) for f in (talk, use, rare)]; [t.start() for t in threads]
    top = dict(wal=0, temp=0, rss=0)
    wal = home + '/data/chats.db-wal'; t = time.time(); calm = None
    while time.time() - t < 240:
        top['wal'] = max(top['wal'], os.path.getsize(wal) if os.path.exists(wal) else 0); top['rss'] = max(top['rss'], e.mem()['Anonymous'])
        tmp = 0
        for fd in os.listdir('/proc/%d/fd' % e.p.pid):
            p = '/proc/%d/fd/%s' % (e.p.pid, fd)
            try: tmp = max(tmp, os.stat(p).st_size if '(deleted)' in os.readlink(p) else 0)
            except OSError: pass
        top['temp'] = max(top['temp'], tmp)
        if tmp > 1e6: vac = [vac[0] or round(time.time() - t0, 1), round(time.time() - t0, 1)]
        if os.environ.get('SOUND') and time.time() - t > 25: break
        if more in ('killlast', 'stoplast') and (tmp > 1e6 and top['wal'] > 50e6 and not os.environ.get('SOON') or tmp > 1e8 and os.environ.get('SOON')): break
        if 'wrote the saved chats anew' in open(home + '/engine.log', errors='replace').read() and not olds(home):
            calm = calm or time.time()
            if time.time() - calm > 12: break
        time.sleep(.1)
    how = None
    if more in ('killlast', 'stoplast'):      # what was said since the VACUUM began, and then the engine is killed
        time.sleep(.5); stop.set(); how = round(e.stop(), 1) if more == 'stoplast' else e.kill(); [x.join() for x in threads]
        e = Engine(engine, home, env); time.sleep(8)
    stop.set(); [x.join() for x in threads]
    if hold: hold.execute('COMMIT'); hold.close()
    done = settled(home, 60); time.sleep(3)
    have = {s: '\n'.join(b for b, in db(home).execute("SELECT body FROM items i JOIN chats c ON c.rowid=i.chat WHERE session_id=? AND kind='user_message'", (s,))) for s in sent}
    lost = {s: [m for m in ms if m + ' ' not in have[s]] for s, ms in sent.items()}
    twice = {s: [m for m in ms if have[s].count(m + ' ') > 1] for s, ms in sent.items()}
    touched = set(deleted) | set(resumed); a = digest(home)
    back = [s for s in deleted if db(home).execute('SELECT 1 FROM chats WHERE session_id=?', (s,)).fetchone()]
    say(mode=more, said_so=open(home + '/engine.log', errors='replace').read().count('the engine stops with something of its chats not saved'), engine_stopped_in_s=how, rewrite_from_to_s=vac, top_mb={k: round(v / 1e6) if k != 'rss' else v for k, v in top.items()}, settled=done, sent={p: len(sent[s]) for p, s in agents}, LOST={dict((s, p) for p, s in agents)[s]: m for s, m in lost.items() if m}, twice=[m for m in twice.values() if m], deleted=len(deleted), back=back,
        kept=same({k: v for k, v in before.items() if k[0] not in touched}, {k: v for k, v in a.items() if k[0] not in touched}), integrity=integrity(home), health=e.raw('/health')[1].get('x-workspacer-chats'), log=logged(home, 6), wal_now=os.path.getsize(wal) if os.path.exists(wal) else 0)
    for name, l in lat.items(): inv = [x[0] for x in l if vac[0] and vac[0] - 1 < x[1] + x[0] and x[1] < vac[1] + 3]; l2 = sorted(l, reverse=True); say(what=name, n=len(l), while_rewritten=(len(inv), max(inv, default=None)), p50=sorted(x[0] for x in l)[len(l) // 2], slowest=l2[:4], not_ok=collections.Counter(str(x[2]) for x in l if x[2] not in (200, 201, 202)))
    if two: say(two=two.raw('/health')[1].get('x-workspacer-chats')); two.stop()
    for p, s in agents: e.get('/sessions/%s/signal' % s, {'signal': 'SIGTERM'})
    time.sleep(1); e.stop(); shutil.rmtree(home)
main()
