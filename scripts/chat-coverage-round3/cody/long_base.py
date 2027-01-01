#!/usr/bin/env python3
"""A Codex thread of more than 20,000 items, made from a real one of a turn, and what builds on it: a fork
(history_base), a fork of that fork, a fork that went back into the old part, an old-style copy. Each is imported
(the engine also killed during it), read item by item, resumed. Time and memory are told.
   long_base.py [turns=4300]   (6 items a turn)"""
from cody_lib import *
import sqlite3, threading
N = int((sys.argv[1:] or [4300])[0]); r = CodyRig('longbase')
peak = [0]
def watch():
    while True:
        try: peak[0] = max(peak[0], int(re.search(r'VmRSS:\s+(\d+)', open('/proc/%d/status' % r.serve.pid).read()).group(1)) // 1024)
        except Exception: pass
        time.sleep(.1)
threading.Thread(target=watch, daemon=True).start()


def stored(id):
    """The marks of a chat as chats.db has them, and how many items it has."""
    d = sqlite3.connect('file:%s/data/chats.db?mode=ro' % r.root, uri=True, timeout=20); out, count = [], 0
    for kind, body in d.execute("select kind, body from items where chat = (select rowid from chats where session_id = ? and agent_id = '') order by id", (id,)):
        b = json.loads(body); count += 1
        k = {'user_message': 'U', 'tool_use': 'C', 'tool_result': 'O', 'assistant_text': 'A'}.get(kind, kind)
        out.append((k, mark(b.get('text') or b.get('content') or b.get('input') or '')))
    return out, count
def turns(*of): return [x for n in of for x in (('U', 'm-%d' % n), ('C', 'm-%d-a' % n), ('O', 'm-%d-a' % n), ('C', 'm-%d-b' % n), ('O', 'm-%d-b' % n), ('A', 'm-%d' % n))]
def look(id, want, when):
    began = time.time()
    # Reading brings it up to its file.
    first = r.http('GET', '/sessions/%s/conversation?limit=50' % id, timeout=300); took = time.time() - began; time.sleep(1.5)
    got, count = stored(id); bad_at = next((i for i, (a, b) in enumerate(zip(got, want)) if a != b), min(len(got), len(want)))
    check('%s: %d items of %d (first read %.1f s, engine at most %d MB)' % (when, count, len(want), took, peak[0]), '' if got == want else '      part at %d: has %s, should %s; status %s %s' % (bad_at, got[bad_at:bad_at + 4], want[bad_at:bad_at + 4], first[0], str(first[1])[:200] if first[0] != 200 else ''))
def db_gone():
    for f in glob.glob(r.root + '/data/chats.db*'): os.remove(f)
def drop_engine(f, kill_after=None):
    r.stop(); db_gone(); peak[0] = 0; f and f(); r.start()
ask = lambda n: 'Q%d m-%d\nTOOL echo m-%d-a\nTOOL echo m-%d-b\nSAY m-%d end-%d' % (n, n, n, n, n, n)
def turn(id, n): r.say(id, ask(n)); r.has(id, 'end-%d' % n, 60); r.settled(id, 30)
def mid(id, n): return next(i.get('uuid') or i.get('message_id') for i in r.http('GET', '/sessions/%s/conversation?limit=3000' % id, timeout=120)[1]['items'] if i['kind'] == 'user_message' and 'Q%d m' % n in i['text'])


def grow():
    """The file's one turn, N times over, with ids of their own."""
    f = rollouts(r)[0]; lines = open(f).read().splitlines(); at = next(i for i, l in enumerate(lines) if '"task_started"' in l)
    head, body = lines[:at], lines[at:]; turn_id = json.loads(body[0])['payload']['turn_id']; whole_, out = '\n'.join(body), lines[:]
    found = set(re.findall(r'(?:msg|call|fc|fco|rs|resp)_[0-9a-f_-]{8,}', whole_)) | {m for m in re.findall(r'"(?:client_id|id)":"([0-9a-f-]{36})"', whole_)}
    body = [l for l in body if '"role":"developer"' not in l and 'environment_context' not in l]
    # Only the first has the instructions of the session before it.
    text = re.sub(r'You are running inside.*?(?=Q1 m-1)', '', '\n'.join(body), flags=re.S)
    for n in range(2, N + 1):
        t = text.replace(turn_id, '%s%08d' % (turn_id[:-8], n))
        for x in found: t = t.replace(x, (x[:-9] + '%01x%08d' % (int(x[-9], 16), n) if len(x) == 36 else x + '_%d' % n))
        t = re.sub(r'm-1\b', 'm-%d' % n, t).replace('Q1 m', 'Q%d m' % n).replace('end-1', 'end-%d' % n)
        out.append(t)
    out = [re.sub(r'"ordinal":\d+', lambda m: '"ordinal":%d' % i, l) for i, l in enumerate('\n'.join(out).split('\n'))]
    # Codex's own index of it, which it makes anew.
    for x in glob.glob(r.home + '/.codex/thread_history_1.sqlite*') + glob.glob(r.home + '/.codex/turn_metadata_1.sqlite*'): os.remove(x)
    open(f, 'w').write('\n'.join(out) + '\n'); print('the file: %.1f MB' % (os.path.getsize(f) / 1e6), flush=True)


try:
    r.start(); s = r.launch('codex', ask(1)); r.has(s, 'end-1', 40); r.settled(s); r.end(s); time.sleep(1)
    drop_engine(grow); all_ = list(range(1, N + 1)); look(s, turns(*all_), 'the long one, imported')
    began = time.time(); f = r.bus('launch.fork', {'sessionId': s}, timeout=300)['sessionId']; r.settled(f, 60); print('fork: %.1f s' % (time.time() - began)); time.sleep(1); look(f, turns(*all_), 'a fork')
    turn(f, N + 1); look(f, turns(*all_, N + 1), 'a fork, one more turn')
    g = r.bus('launch.fork', {'sessionId': f}, timeout=300)['sessionId']; r.settled(g, 60); turn(g, N + 2); look(g, turns(*all_, N + 1, N + 2), 'a fork of the fork')
    b = r.bus('launch.fork', {'sessionId': s}, timeout=300)['sessionId']; r.settled(b, 60); time.sleep(1); back = N - 100
    for _ in range(60):
        try: r.bus('sessions.revert', {'sessionId': b, 'userMessageId': mid(b, back)}, timeout=120); break
        except Refused as e:
            if 'not open yet' not in str(e): raise
            time.sleep(1)       # Codex is still reading it.
    time.sleep(1); turn(b, N + 3); look(b, turns(*range(1, back), N + 3), 'a fork gone back into the old part')
    want = {f: turns(*all_, N + 1), g: turns(*all_, N + 1, N + 2), b: turns(*range(1, back), N + 3), s: turns(*all_)}
    r.restart(); [look(x, want[x], 'killed, up') for x in (f, b)]
    for x in (f, g, b): r.end(x)
    for x in (f, g, b): print('     files:', [(os.path.basename(p)[28:], os.path.getsize(p), 'base' if rows(p)[0]['payload'].get('history_base') else '-') for p in rollouts(r, r.thread(x).get('thread_id') or r.thread(x).get('thread') or 'none')])
    drop_engine(None); look(g, want[g], 'the fork of the fork, imported'); look(f, want[f], 'the fork, imported'); look(b, want[b], 'the one gone back, imported')
    r.stop(); db_gone(); r.start()
    for i in range(8):
        # Killed all along an import, each time another part further.
        th = threading.Thread(target=lambda: r.http('GET', '/sessions/%s/conversation?limit=5' % g), daemon=True)
        def go():
            try: r.http('GET', '/sessions/%s/conversation?limit=5' % g, timeout=60)
            except Exception: pass
        threading.Thread(target=go, daemon=True).start(); time.sleep(.3 + .35 * i); r.kill(); print('     killed after %.2f s: %d items' % (.3 + .35 * i, stored(g)[1]), flush=True); r.start()
    s_, n_ = r.http('GET', '/chats/import'); print('     import says', str(n_)[:300])
    r.http('POST', '/chats/import'); time.sleep(1)
    look(g, want[g], 'the fork of the fork, after 8 kills in its import')
    r.launch('codex', None, resume=g); r.settled(g, 60); time.sleep(1); turn(g, N + 9); look(g, want[g] + turns(N + 9), 'resumed, a turn')
    print('%d bad' % len(bad))
finally: r.close()
