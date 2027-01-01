#!/usr/bin/env python3
"""What readers of a chat do when the store or the engine is in trouble.

  store.py unopenable     chats.db written by a later version
  store.py damaged        one chat's rows are garbage
  store.py midturn <p>    kill -9 while <p> answers, three times
  store.py long           a chat of more than 5000 items
  store.py upgrade <p> [kill]  a chat begun under COV_OLD (default main), opened by COV_BIN
  store.py terminal <p> [n]  how many of n terminal launches lose the first answer from the live chat"""
import sqlite3, sys
import rig as R
from rig import *


def every_read(rig, id, word):
    """What each reader answers, in one line each: does it hold `word`, or what does it say."""
    def line(what, run):
        try: said = run()
        except Exception as e: said = 'ERROR %s' % e
        text = said if isinstance(said, str) else json.dumps(said, ensure_ascii=False)
        echo = 'find' in what or 'search' in what  # these repeat the query
        print('  %-28s %-5s %s' % (what, '-' if echo else 'has' if word in text else 'LACKS', '' if word in text and not echo else text[:330].replace('\n', ' ')), flush=True)
    b = lambda m, **p: rig.bus(m, dict(p, sessionId=id))
    line('engine conversation', lambda: rig.http('GET', '/sessions/%s/conversation' % id))
    line('engine summary_source', lambda: rig.http('GET', '/sessions/%s/conversation?summary_source=1' % id))
    line('engine find', lambda: rig.http('GET', '/sessions/%s/find?q=%s' % (id, word)))
    line('engine search', lambda: rig.http('GET', '/search?q=' + word))
    line('engine handoff', lambda: rig.http('POST', '/sessions/%s/handoff' % id, {'no_persist': True}))
    line('sessions.conversation', lambda: b('sessions.conversation'))
    line('sessions.transcript', lambda: b('sessions.transcript'))
    line('sessions.find', lambda: b('sessions.find', query=word))
    line('sessions.search', lambda: rig.bus('sessions.search', {'query': word}))
    line('launch.handoffBrief', lambda: (lambda r: json.dumps(r) + (open(r['path']).read() if r.get('path') else ''))(b('launch.handoffBrief')))
    line('mcp get_conversation', lambda: rig.mcp_call('get_conversation', {'sessionId': id}))
    line('mcp lastMessage', lambda: rig.mcp_call('get_conversation', {'sessionId': id, 'lastMessage': True}))
    line('mcp get_transcript', lambda: rig.mcp_call('get_transcript', {'sessionId': id}))
    line('mcp ask_fork', lambda: rig.mcp_call('ask_fork', {'sessionId': id, 'question': 'what was said?'}))
    line('cli logs', lambda: (lambda p: p.stdout + p.stderr)(rig.cli('logs', id)))


def two_stopped(rig):
    rig.start(); ids = {}
    for p in ('copilot', 'acp'):
        ids[p] = rig.launch(p, 'SAY walrus-%s' % p); print(p, 'answered', rig.has(ids[p], 'walrus'))
        rig.settled(ids[p]); rig.end(ids[p])
    rig.stop(); return ids


def unopenable(rig):
    ids = two_stopped(rig); path = rig.root + '/data/chats.db'
    print(os.listdir(rig.root + '/data'))
    c = sqlite3.connect(path); v = c.execute('pragma user_version').fetchone(); c.execute('pragma user_version=99'); c.commit(); c.close(); print('version was', v)
    rig.start()
    req = urllib.request.urlopen('http://127.0.0.1:%d/health' % rig.api); print('health header:', req.headers.get('x-workspacer-chats'))
    every_read(rig, ids['copilot'], 'walrus-copilot')
    n = rig.launch('acp', 'SAY fresh-seal'); print('a new chat works in memory:', rig.has(n, 'fresh-seal'))
    rig.stop(); c = sqlite3.connect(path); c.execute('pragma user_version=%d' % v); c.commit(); c.close(); rig.start()
    print('back once the file is readable:', 'walrus-copilot' in str(rig.chat(ids['copilot'])))


def damaged(rig):
    ids = two_stopped(rig); path = rig.root + '/data/chats.db'
    c = sqlite3.connect(path)
    for (sql,) in c.execute('select sql from sqlite_master where sql is not null'): print('  ', ' '.join(sql.split())[:200])
    c.close()
    data = open(path, 'rb').read(); page = int.from_bytes(data[16:18], 'big'); at = data.find(b'walrus-copilot')
    print('page size', page, 'at page', at // page)
    hit = at // page * page; keep = data[hit:hit + page]
    open(path, 'wb').write(data[:hit] + b'\xff' * page + data[hit + page:]); rig.start()
    every_read(rig, ids['copilot'], 'walrus-copilot'); print('the other chat:', rig.chat(ids['acp'])[-1:], rig.http('GET', '/sessions/%s/conversation' % ids['acp'])[0])


def midturn(rig, provider):
    rig.start(); words = lambda t: ' '.join('w%d-%d' % (t, n) for n in range(1, 161))
    id = rig.launch(provider, 'SLOW 4\nSAY ' + words(0)); bad = 0
    for t in range(3):
        if t: rig.say(id, 'SLOW 4\nSAY ' + words(t))
        seen = rig.has(id, 'w%d-9' % t, 40) if t != 1 else rig.has(id, 'w1-159', 40)
        rig.kill(); time.sleep([0.1, 1, 6][t]); rig.start()
        whole = rig.has(id, 'w%d-160' % t, 40); rig.settled(id)
        chat = rig.chat(id); text = ''.join(str(x) for k, x in chat if k == 'assistant_text')
        counts = {n: text.count('w%d-%d ' % (t, n)) + (text.count('w%d-160' % t) if n == 160 else 0) for n in range(1, 161)}
        off = {n: c for n, c in counts.items() if c != 1}; asked = sum('SLOW 4\nSAY w%d-1 ' % t in str(x) for k, x in chat if k == 'user_message')
        ok = whole and not off and asked == 1; bad += not ok
        print('%-4s %s kill %d: started %s whole %s, words off %s, question %dx, kinds %s' % ('ok' if ok else 'FAIL', provider, t, seen, whole, dict(list(off.items())[:5]), asked, [k for k, _ in chat]), flush=True)
    rig.end(id); rig.restart(); text = str(rig.chat(id))
    print('%s stopped + restart: %s' % (provider, all('w%d-160' % t in text for t in range(3))))


def long(rig):
    rig.start(); n = 3100
    id = rig.launch('antigravity', 'first-heron\n' + '\n'.join('TOOL echo heron-%d' % i for i in range(n)) + '\nSAY last-heron')
    print('done', rig.has(id, 'last-heron', 50)); rig.settled(id)
    for phase in ('running', 'after kill', 'stopped'):
        if phase == 'after kill': rig.restart()
        if phase == 'stopped': rig.end(id); rig.restart()
        s, r = rig.http('GET', '/sessions/%s/conversation' % id); print('==', phase, 'whole read:', len(r['items']), 'items, first_seq', r['first_seq'], 'window', r['window_first_seq'], 'seq', r['seq'])
        s, o = rig.http('GET', '/sessions/%s/conversation?limit=5&before=6' % id); print('  oldest page has the question:', 'first-heron' in json.dumps(o), len(o['items']))
        for what, word in (('newest', 'last-heron'), ('oldest', 'heron-0'), ('question', 'first-heron')): print(' ', what, word); every_read(rig, id, word) if phase == 'stopped' and what != 'newest' else None


def upgrade(rig, provider, how='stop'):
    new, old = R.BIN, os.environ.get('COV_OLD', '/home/user/covbin/main')
    R.BIN = old; rig.start()
    def begin(text):
        # main loses a first message to Pi and OpenCode, so it follows the start.
        if provider not in ('pi', 'opencode'): return rig.launch(provider, text)
        id = rig.launch(provider); time.sleep(6); rig.http('POST', '/sessions/%s/message' % id, {'text': text}); return id
    live = begin('TOOL echo old-tool\nSAY old-live-otter'); print('old build answers', rig.has(live, 'old-live-otter')); rig.settled(live)
    gone = begin('SAY old-stopped-otter'); rig.has(gone, 'old-stopped-otter'); rig.settled(gone); rig.end(gone)
    rig.kill() if how == 'kill' else rig.stop(); R.BIN = new; rig.start()
    print(provider, 'mode of the running one:', rig.row(live).get('mode'), 'chat:', [(k, str(t)[:60]) for k, t in rig.chat(live)])
    print(provider, 'stopped one:', rig.http('GET', '/sessions/%s/conversation' % gone)[0], rig.chat(gone))
    try: rig.say(live, 'SAY new-otter'); print(provider, 'goes on:', rig.has(live, 'new-otter', 30))
    except Refused as e: print(provider, 'cannot go on:', e)
    rig.settled(live); rig.restart(); print(provider, 'after a restart:', [(k, str(t)[:40]) for k, t in rig.chat(live)])
    try:
        rig.launch(provider, 'SAY resumed-otter', resume=gone); print(provider, 'stopped one resumed:', rig.has(gone, 'resumed-otter', 30), 'in order:', str(rig.chat(gone)).find('old-stopped') < str(rig.chat(gone)).find('resumed-otter'), [(k, str(t)[:60]) for k, t in rig.chat(gone)])
    except Refused as e: print(provider, 'resume refused:', e)


def terminal(rig, provider, n='8'):
    rig.start(); lost = 0
    for i in range(int(n)):
        id = rig.launch(provider, 'q1\nTOOL echo $((1000+1))-ran\nSAY a1', transport='pty'); ok = rig.has(id, 'a1', 9); lost += not ok
        if not ok: print(i, 'lost', [k for k, _ in rig.chat(id)], rig.row(id).get('mode'))
        rig.end(id)
    print(provider, 'lost', lost, 'of', n)


if __name__ == '__main__':
    rig = Rig('store-' + '-'.join(sys.argv[1:]))
    try: {'unopenable': unopenable, 'damaged': damaged, 'midturn': midturn, 'long': long, 'upgrade': upgrade, 'terminal': terminal}[sys.argv[1]](rig, *sys.argv[2:])
    finally: rig.close()
