#!/usr/bin/env python3
"""One turn of very many calls (made 50 at a time), the first thing in it a call only the rollout has; the engine is
killed once all are made, while the answer is written. Are they all in the chat?   huge_turn.py <calls=10400>"""
from settle_lib import *
import sqlite3, threading
n = int((sys.argv[1:] or [10400])[0]); r = CodyRig('huge-%d' % n); peak = [0]
def watch():
    while True:
        try: peak[0] = max(peak[0], int(re.search(r'VmRSS:\s+(\d+)', open('/proc/%d/status' % r.serve.pid).read()).group(1)) // 1024)
        except Exception: pass
        time.sleep(.1)
def stored(id):
    d = sqlite3.connect('file:%s/data/chats.db?mode=ro' % r.root, uri=True, timeout=20)
    return d.execute("select count(*), min(id), max(id) from items where chat = (select rowid from chats where session_id = ? and agent_id = '')", (id,)).fetchone()
try:
    threading.Thread(target=watch, daemon=True).start()
    r.start(); id = r.launch('codex', 'Q1 a\nSAY end-1', transport='stream'); r.has(id, 'end-1', 40); r.settled(id)
    calls = ''.join('%sTOOL echo m-%d\n' % ('+' if i % 50 else '', i) for i in range(n)); began = time.time()
    r.say(id, 'Q2 b\nCALL view_image {"path": "/m-fo-1.png"}\n' + calls + 'SLOW 25\nSAY ' + ' '.join('v%d' % i for i in range(60)) + ' end-2')
    while time.time() < began + 3000:
        if any('v5 ' in str(i.get('text')) and i['kind'] == 'assistant_text' for i in r.http('GET', '/sessions/%s/conversation?limit=3' % id)[1]['items']): break
        time.sleep(1)
    time.sleep(1.5); print('the calls took %d s, in chats.db %s, engine at most %d MB' % (time.time() - began, stored(id), peak[0]), flush=True)
    peak[0] = 0; began = time.time(); r.restart(); print('up after %.1f s' % (time.time() - began), flush=True); r.has(id, 'end-2', 60); r.settled(id); time.sleep(3); print('turn over, in chats.db', stored(id), 'engine at most %d MB' % peak[0], flush=True)
    r.end(id); time.sleep(3); had = stored(id)[0]
    r.anew(); r.http('GET', '/sessions/%s/conversation?limit=5' % id, timeout=300); time.sleep(4); want = stored(id)[0]
    check('a turn of %d calls: items in the chat' % n, '' if had == want else '      %d in the chat, %d in an import' % (had, want)); panics(r)
    print('\n'.join(l[:200] for l in open(r.root + '/serve.log') if 'oldest' in l or 'too long' in l)); print('%d bad' % len(bad))
finally: r.close()
