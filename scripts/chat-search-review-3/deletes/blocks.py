#!/usr/bin/env python3
"""state.db is rewritten while the app is used: how long do the start, hooks, sends, History and new agents wait, and is anything lost?
  blocks.py ENGINE HOME [reader]"""
import uuid, collections, urllib.request
from statelib import *
engine, base, *more = sys.argv[1:]; home = os.path.abspath(base) + '-bl%d' % os.getpid(); env = copy(base, home); fresh('plant(*a)', home); before = fresh('sdigest(*a)', home)
hold = None
if more: hold = sqlite3.connect('file:%s?mode=ro' % state(home), uri=True, isolation_level=None, check_same_thread=False); hold.execute('BEGIN'); hold.execute('SELECT COUNT(*) FROM sessions').fetchone()
e = Engine(engine, home, env); t0 = time.time(); stop = threading.Event(); lat = collections.defaultdict(list)
def timed(n, f): t = time.time(); r = f(); lat[n].append((round(time.time() - t, 2), round(t - t0, 1), r[0] if isinstance(r, tuple) else r)); return r
hook = open(home + '/engine.log').read().split('hook_addr=')[1].split()[0]; sent = []
def hooks():
    s = str(uuid.uuid4()); n = 0
    while not stop.is_set():
        n += 1; b = json.dumps(dict(hook_event_name='UserPromptSubmit', session_id=s, cwd=home, prompt='hookprompt%d ' % n)).encode()
        def post():
            for path in ('/hook', '/hooks/UserPromptSubmit', '/'):
                try: return urllib.request.build_opener(urllib.request.ProxyHandler({})).open(urllib.request.Request('http://%s%s' % (hook, path), b, {'content-type': 'application/json'}), timeout=60).status
                except urllib.error.HTTPError as x: r = x.code
            return r
        r = timed('hook', post); sent.append(n) if r == 200 else None; time.sleep(.03)
def use():
    while not stop.is_set(): timed('history', lambda: e.get('/history?limit=50')); timed('new agent', lambda: bench.spawn(e, 'pi', str(uuid.uuid4()), 'brandnew')); time.sleep(.2)
a = str(uuid.uuid4()); bench.spawn(e, 'copilot', a, 'starts')
def talk():
    while not stop.is_set(): timed('send', lambda: e.get('/sessions/%s/message' % a, {'text': 'more'})); time.sleep(.3)
ts = [threading.Thread(target=f) for f in (hooks, use, talk)]; [t.start() for t in ts]; vac = []
while time.time() - t0 < 14:
    if temp(e) > 1e6: vac.append(round(time.time() - t0, 2))
    time.sleep(.01)
stop.set(); [t.join() for t in ts]; mid = planted(home)
if hold: hold.execute('COMMIT'); hold.close(); time.sleep(3)
time.sleep(2); c = sqlite3.connect('file:%s?mode=ro' % state(home), uri=True); got = c.execute("SELECT COUNT(*) FROM events WHERE payload_json LIKE '%hookprompt%'").fetchone()[0]; c.close()
e.get('/sessions/%s/signal' % a, {'signal': 'SIGTERM'}); time.sleep(.5); e.stop()
say(reader=bool(more), ready_s=round(e.ready, 2), temp_file_seen=(vac[:1], vac[-1:]), rebuilt=logcount(home, DONE), hooks=(len(sent), got), planted_then=mid, planted=planted(home), due=fresh('sdigest(*a)', home)['due'], integrity=fresh('sdigest(*a)', home)['integrity'], log=re.findall('rebuilt the db.*', open(home + '/engine.log').read()))
for n, l in lat.items(): say(what=n, n=len(l), slowest=sorted(l, reverse=True)[:3], status=collections.Counter(str(x[2]) for x in l))
shutil.rmtree(home)
