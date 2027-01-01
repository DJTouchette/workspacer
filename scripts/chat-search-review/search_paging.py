"""Paging while chats are written, added and used: whatever said the word when
the search began must be on one of the pages.  search_paging.py"""
import sqlite3, glob, uuid, json, threading, datetime, random
from rig import *; import search_oracle as o
rig = Rig('search-paging')
try:
    rig.start(); live = [rig.launch('acp', 'SAY walrus live %d' % n) for n in range(3)]
    for s in live: rig.has(s, 'walrus', 30)
    time.sleep(1); rig.stop(); path = glob.glob(rig.root + '/data/*chats.db')[0]; db = sqlite3.connect(path); now = int(time.time() * 1000); ids = []
    iso = lambda ms: datetime.datetime.fromtimestamp(ms / 1000, datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%S.000Z')
    for c in range(700):
        id = str(uuid.uuid4()); ids.append(id); at = now - (c // 3) * 3600_000 * 5
        row = db.execute('INSERT INTO chats (session_id, provider, cwd, seq, revision, created_at, updated_at) VALUES (?,?,?,?,?,?,?)', (id, 'acp', rig.project, 9, 1, at, at)).lastrowid
        for k in range(1, 1 + c % 6): db.execute('INSERT INTO items (chat, id, seq, kind, at, body) VALUES (?,?,?,?,?,?)', (row, k, k, 'assistant_text', iso(at), json.dumps({'text': 'the walrus %d %d' % (c, k), 'message_id': 'm%d' % k, 'timestamp': iso(at)})))
    db.commit(); db.close(); rig.start(); want = {id: min(3, c % 6) for c, id in enumerate(ids)}
    for phase in ('still', 'busy'):
        stop = threading.Event(); other = Rig.__new__(Rig); other.__dict__ = dict(rig.__dict__, ws=None)
        again = [rig.launch('acp', None, resume=s) if phase == 'busy' else s for s in live]
        def work():
            n = 0
            while not stop.is_set():
                n += 1
                try: other.say(random.choice(again), 'SAY walrus again %d' % n)
                except Exception as e: print('say', str(e)[:100]); time.sleep(1)
                time.sleep(.15)
        t = threading.Thread(target=work)
        if phase == 'busy': t.start()
        for limit in (100, 30, 7):
            got, twice, n, cursor = {}, 0, 0, None
            while True:
                r = rig.bus('sessions.search', dict(query='walrus', limit=limit, **({'cursor': cursor} if cursor else {}))); n += 1
                for h in r['results']:
                    k = got.setdefault(h['session_id'], set()); twice += h['item'] in k; k.add(h['item'])
                cursor = r.get('next')
                if not cursor: break
            lost = {i: (len(got.get(i, ())), w) for i, w in want.items() if len(got.get(i, ())) != w}
            print(phase, 'limit', limit, 'pages', n, 'sessions', len(got), 'twice', twice, 'wrong count', len(lost), list(lost.values())[:5], 'live missing', [s for s in live if s not in got], r.get('incomplete'), flush=True)
        stop.set(); t.is_alive() and t.join()
finally: rig.close()
