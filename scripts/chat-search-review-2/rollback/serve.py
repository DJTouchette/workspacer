"""The real `workspacer serve` of each version on one data folder: head -> OLD -> head. Real Codex, Copilot, OpenCode, Pi and ACP CLIs, stand-in Claude and agy; hub files, jobs, links, config, sidebar; agents that go on under their shims.
   serve.py OLD [kill] [providers,...]      source kit/env.sh first; OLD: pr3, main, fc"""
import sys
sys.path.insert(0, '/tmp/claude-0/s/685939380405/scratchpad/kit')
import rig as shared
from rig import *
from lib import db, digest, same, sound, raw_has, behind, code
import re, sqlite3, urllib.parse

old = sys.argv[1]; hard = 'kill' in sys.argv; bad = []
PROV = next((a.split(',') for a in sys.argv[2:] if a != 'kill'), ['claude', 'claude:pty', 'codex', 'codex:pty', 'copilot', 'opencode', 'pi', 'antigravity', 'acp'])
use = lambda v: setattr(shared, 'BIN', S + '/bin/%s/dev' % v)


def check(what, ok, why=''):
    print('%-5s %s%s' % ('ok' if ok else 'FAIL', what, '' if ok else ': ' + str(why)[:900]), flush=True)
    if not ok: bad.append(what)


def hub_state(rig):
    """What the hub knows, as its own methods tell it."""
    out = {}
    for name, method, params in (('jobs', 'jobs.list', {}), ('peers', 'federation.peers', {}), ('sidebar', 'sidebar.get', {}), ('config', 'config.get', {}), ('kept', 'sessions.kept', {}), ('analytics', 'analytics.recent', {}), ('memory', 'memory.list', {}), ('push', 'push.list', {}), ('history', 'sessions.history', {'limit': 200}), ('triage', 'sessions.snapshots', {})):
        try: out[name] = rig.bus(method, params)
        except Exception as e: out[name] = 'REFUSED %s' % e
    return out


def plain(k, v):
    """Without what time and agents change on any version (head -> head does too)."""
    if k == 'analytics' and isinstance(v, list): return sorted((r['sessionId'], r['provider'], r['model'], r['inputTokens'], r['outputTokens'], r['costUSD']) for r in v)
    if k == 'sidebar' and isinstance(v, dict): return sorted((i, n) for i, n in [(x, 'Renamed on head' in json.dumps(v)) for x in ids.values() if x in json.dumps(v)])
    return v


def find(rig, w):
    r = rig.http('GET', '/search?limit=100&q=' + urllib.parse.quote(w))[1]
    return [h['session_id'] for h in r.get('results', [])], r.get('incomplete')


def ask(c): return 'zu%s\nTOOL echo tool-ran\nSAY zr%s it is' % (c, c)


def texts(rig, id): return [(k, str(t)) for k, t in rig.chat(id) if k in ('user_message', 'assistant_text')]


def whole(rig, id, codes):
    """Each message and its answer once, in order."""
    t = texts(rig, id); got = []
    for k, x in t:
        for c in codes:
            if k == 'user_message' and 'zu' + c in x: got.append('u' + c)
            if k == 'assistant_text' and 'zr' + c in x: got.append('a' + c)
    want = [p + c for c in codes for p in 'ua']
    return got == want, 'got %s want %s' % (got, want)


rig = Rig('serve-%s%s' % (old, '-kill' if hard else '')); ids, codes, gone = {}, {}, {}
down = lambda: rig.kill() if hard else rig.stop()


def says(name, text_code, by):
    id = ids[name]; codes[name].append(text_code)
    if rig.row(id).get('mode', 'stopped') == 'stopped':
        rig.launch(name.split('#')[0].split(':')[0], ask(text_code), resume=id, **({'transport': 'pty'} if ':pty' in name else {}))
    else: rig.say(id, ask(text_code))


def settle(names, wait=150):
    for n in names:
        if not rig.has(ids[n], 'zr' + codes[n][-1], wait): print('   ! no answer from', n, str(rig.chat(ids[n])[-3:])[:300])
        rig.settled(ids[n], 60)


def chats(phase, search=True):
    for n, id in ids.items():
        end = time.time() + 20
        while True:
            ok, why = whole(rig, id, codes[n])
            if ok or time.time() > end: break
            time.sleep(.4)
        if not ok: check('%s: chat of %s' % (phase, n), False, why)
    if search:
        left = {(w + c, n) for n in ids for c in codes[n] for w in ('zu', 'zr')}; t = time.time(); silent = []
        while left and time.time() - t < 30:
            for w, n in list(left):
                hit, inc = find(rig, w)
                if ids[n] in hit: left.discard((w, n))
                elif not inc: silent.append((w, n))
            time.sleep(.3)
        check('%s: every message is found (%.1fs)' % (phase, time.time() - t), not left, left); check('%s: not silent meanwhile' % phase, not silent, silent[:5])
        for id, (n, cs) in gone.items():
            h = [w + c for c in cs for w in ('zu', 'zr') if id in find(rig, w + c)[0]]
            check('%s: deleted %s is not found nor shown' % (phase, n), not h and not rig.chat(id), h or rig.chat(id))


def names_of(v): return sorted('%s/%s' % (d[len(rig.root) + 1:], f) for base in (rig.config, rig.root + '/data') for d, _, fs in os.walk(base) for f in fs if 'transcripts' not in d)


try:
    use('head'); rig.start(); time.sleep(4)  # a launch at once is refused: "requires a configured execution service"
    for p in PROV:
        for k in ('#runs', '#ended'):
            prov, _, tr = p.partition(':'); c = code()
            try: id = rig.launch(prov, ask(c), **({'transport': tr} if tr else {}))
            except Exception as e: print('   ! LAUNCH', p, str(e)[:300]); continue
            ids[p + k], codes[p + k] = id, [c]
            if prov == 'opencode': settle([p + k])  # two first starts at once get in each other's way
    settle(ids)
    for n in ids:
        if n.endswith('ended') and rig.row(ids[n]).get('mode') != 'stopped': rig.end(ids[n])
    rig.bus('jobs.upsert', {'name': 'nightly', 'enabled': True, 'trigger': {'kind': 'interval', 'everyMinutes': 600}, 'action': {'kind': 'shell', 'shell': {'command': 'echo x', 'cwd': rig.project}}})
    open(rig.config + '/peer-b.token', 'w').write('x' * 40); os.chmod(rig.config + '/peer-b.token', 0o600)
    try: rig.bus('federation.addPeer', {'name': 'b', 'url': 'ws://127.0.0.1:1', 'tokenFile': 'peer-b.token'})
    except Exception as e: print('   ! addPeer', e)
    first = next(iter(ids.values()))
    for m, a in (('sidebar.set', {'firstTidyDecided': True}), ('sessions.rename', {'sessionId': first, 'name': 'Renamed on head'}), ('sessions.attachReference', {'sessionId': first, 'url': 'https://github.com/a/b/issues/7'}), ('sessions.linkPullRequest', {'sessionId': first, 'url': 'https://github.com/a/b/pull/8'})):
        try: rig.bus(m, a)
        except Exception as e: print('   ! %s %s' % (m, str(e)[:200]))
    p = rig.cli('token', 'create', '--scope', 'view', '--label', 'phone', '--json'); print('   token', p.returncode, p.stderr[:200])
    chats('head'); before = hub_state(rig); files = names_of('head'); down(); d0 = digest(rig.root)

    use(old); rig.start(); print('   %s is up; /health says %s' % (old, rig.http('GET', '/health', raw=True)))
    hd = urllib.request.build_opener(urllib.request.ProxyHandler({})).open('http://127.0.0.1:%d/health' % rig.api).headers.get('x-workspacer-chats'); check(old + ': the chats open', not hd, hd)
    now = hub_state(rig)
    for k in before:
        if k in ('triage', 'history'): continue
        check('%s: %s as head left it' % (old, k), plain(k, now[k]) == plain(k, before[k]), 'head %s\n      now %s' % (str(plain(k, before[k]))[:900], str(plain(k, now[k]))[:900]))
    rows = lambda h: {r.get('session_id') or r.get('sessionId') or r.get('id') for r in (h.get('sessions') or h.get('rows') or h.get('entries') or [])} if isinstance(h, dict) else h
    check(old + ': History has the same sessions', rows(now['history']) == rows(before['history']), (rows(before['history']), rows(now['history'])))
    chats(old, search=False)
    for n in list(ids): says(n, code(), old)
    settle(ids); chats(old + ' went on', search=False)
    for p in PROV:
        prov, _, tr = p.partition(':'); c = code()
        try: ids[p + '#old'] = rig.launch(prov, ask(c), **({'transport': tr} if tr else {})); codes[p + '#old'] = [c]
        except Exception as e: print('   ! LAUNCH on', old, p, str(e)[:300])
    settle([n for n in ids if n.endswith('#old')])
    for n in (PROV[0] + '#ended', PROV[-1] + '#ended', (PROV + PROV)[2] + '#ended'):
        if n in ids:
            rig.end(ids[n]); time.sleep(.5)
            try: print('   forget', n, rig.bus('sessions.forget', {'sessionId': ids[n]})); gone[ids[n]] = (n, codes.pop(n)); del ids[n]
            except Exception as e: print('   ! forget', n, str(e)[:200])
    chats(old + ' with new chats', search=False); mid = hub_state(rig)
    fly = [n for n in ids if n.endswith('#runs')][:3] if hard else []
    for n in fly: says(n, code(), old)
    if fly: time.sleep(4)  # one that Claude or Codex did not get before a kill is on no record (documented)
    down()

    use('head'); rig.start(); up = time.time()
    hd = urllib.request.build_opener(urllib.request.ProxyHandler({})).open('http://127.0.0.1:%d/health' % rig.api).headers.get('x-workspacer-chats'); check('head again: the chats open', not hd, hd)
    chats('head again'); now = hub_state(rig)
    for k in before:
        if k in ('triage', 'history'): continue
        check('head again: %s as %s left it' % (k, old), plain(k, now[k]) == plain(k, mid[k]), 'was %s\n      now %s' % (str(plain(k, mid[k]))[:900], str(plain(k, now[k]))[:900]))
    for n in list(ids): says(n, code(), 'head')
    settle(ids); chats('head goes on'); time.sleep(3)
    hit = raw_has(rig.root, [c for _, cs in gone.values() for c in cs]); check('no bytes of the deleted chats', not hit, hit)
    for root, _, fs in [*os.walk(rig.root + '/data'), *os.walk(rig.config)]:
        for f in fs:
            if f.endswith(('.db', '.sqlite')): check('sound: ' + f, sqlite3.connect('file:%s/%s?mode=ro' % (root, f), uri=True).execute('PRAGMA integrity_check').fetchone()[0] == 'ok')
    print('   files of head:', files)
    log = open(rig.root + '/serve.log').read(); print('   log:', *sorted({re.sub(r'^\S+ ', '', l)[:220] for l in log.splitlines() if ('WARN' in l or 'ERROR' in l or 'panicked' in l) and 'checkpoint' not in l})[:25], sep='\n      ')
finally:
    rig.close(); print('FAULTS', len(bad), bad)
