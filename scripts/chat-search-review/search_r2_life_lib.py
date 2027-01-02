import threading
from search_life_lib import *
def hits(rig, q, id=None):
    try: r = rig.http('GET', '/search?limit=100&q=' + urllib.parse.quote(q), timeout=20)[1]
    except Exception as e: return None, str(e)[:80]
    if not isinstance(r, dict): return None, str(r)[:80]
    return [h for h in r['results'] if id in (None, h['session_id'])], r.get('incomplete')
def bad(m): BAD.append(m); print('FAIL', m, flush=True)
def last_user(rig, id, w):
    u = [i for i in rig.items(id) if i['kind'] == 'user_message' and w in i['text']][-1]
    return u.get('uuid') or u.get('message_id')
def revert(rig, id, w): return rig.bus('sessions.revert', {'sessionId': id, 'userMessageId': last_user(rig, id, w)})
def turn(rig, id, w, more=''):
    rig.say(id, 'ask%s\n%sSAY said%s ok' % (w, more, w)); ok = rig.has(id, 'said' + w, 40); rig.settled(id)
    if not ok: print('   no answer', w, flush=True)
def watch(rig, qs, id, secs, every=.05):
    """[(t, q, n, incomplete)] of every search that found one of qs"""
    t0 = time.time(); out = []; n = 0
    while time.time() - t0 < secs:
        for q in qs:
            h, inc = hits(rig, q, id); n += 1
            if h: out.append((round(time.time() - t0, 2), q, len(h), inc))
        time.sleep(every)
    return out, n
def files(rig, p): return glob.glob(rig.home + ('/.claude/projects/**/*.jsonl' if p == 'claude' else '/.codex/sessions/**/*.jsonl'), recursive=True)
def file_of(rig, p, w): return [f for f in files(rig, p) if w in open(f).read() and '/subagents/' not in f][0]
def outside(rig, p, f, text, *more):
    name = os.path.basename(f)[:-6]
    if p == 'claude': c = ['claude', '--dangerously-skip-permissions', '--resume', name, *more, '-p', text]
    else: c = ['codex', 'exec', '--dangerously-bypass-approvals-and-sandbox', 'resume', re.search(r'[0-9a-f]{8}-[0-9a-f-]{27}$', name).group(0), text]
    r = subprocess.run(c, env=rig.env(), cwd=rig.project, capture_output=True, text=True, timeout=60, stdin=subprocess.DEVNULL); return r.stdout[-200:] + r.stderr[-200:]
def start_and_poll(rig, qs, id, secs):
    """start() while another thread searches as soon as the engine answers"""
    found, n = [], [0]; stop = threading.Event(); t0 = time.time(); up = [None]
    def go():
        while not stop.is_set():
            for q in qs:
                h, inc = hits(rig, q, id)
                if h is None: time.sleep(.02); continue
                if up[0] is None: up[0] = time.time()
                n[0] += 1
                if h: found.append((round(time.time() - up[0], 2), q, len(h), inc))
            time.sleep(.03)
    t = threading.Thread(target=go); t.start(); rig.start(); time.sleep(secs); stop.set(); t.join(); return found, n[0]
