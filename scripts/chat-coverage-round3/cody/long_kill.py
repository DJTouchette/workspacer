#!/usr/bin/env python3
"""After long_base.py (its folder is used again): the import of a thread that builds on 25,800 items, killed once at
each of several points, then finished: is the chat whole, without doubles?"""
from cody_lib import *
import sqlite3, threading
CodyRig.settle_in = lambda *a: None
r = CodyRig('longbase', fresh=False)
def stored(id):
    d = sqlite3.connect('file:%s/data/chats.db?mode=ro' % r.root, uri=True, timeout=20)
    return [(k, mark(json.loads(b).get('text') or json.loads(b).get('content') or json.loads(b).get('input') or '')) for k, b in d.execute("select kind, body from items where chat = (select rowid from chats where session_id = ? and agent_id = '') order by id", (id,))]
def drop():
    for f in glob.glob(r.root + '/data/chats.db*'): os.remove(f)
try:
    r.start()
    d = sqlite3.connect('file:%s/data/chats.db?mode=ro' % r.root, uri=True); ids = [x for x, in d.execute("select session_id from chats")]; d.close()
    for p in glob.glob(r.home + '/.workspacer/codex-threads/*.json'): ids.append(os.path.basename(p)[:-5])
    for id in sorted(set(ids)):
        r.stop(); drop(); r.start(); r.http('GET', '/sessions/%s/conversation?limit=5' % id, timeout=120); time.sleep(1); want = stored(id); print(id[:8], len(want), 'items when nothing stops it', flush=True)
        if len(want) < 20000: continue
        for after in (.9, 1.2, 1.5, 1.8, 2.1):
            r.stop(); drop(); r.start()
            def go():
                try: r.http('GET', '/sessions/%s/conversation?limit=5' % id, timeout=60)
                except Exception: pass
            threading.Thread(target=go, daemon=True).start(); time.sleep(after); r.kill()
            n1 = len(stored(id)); r.start(); r.http('GET', '/sessions/%s/conversation?limit=5' % id, timeout=120); time.sleep(1); got = stored(id)
            check('%s killed after %.1f s with %d items there, then finished: %d' % (id[:8], after, n1, len(got)), '' if got == want else '      part at %s' % next((i for i, (a, b) in enumerate(zip(got, want)) if a != b), 'the end'))
    print('%d bad' % len(bad))
finally: r.close()
