"""claude: page 1, a restart, page 2: a chat below page 1 that went on outside before the search is brought up in between."""
from search_r2_life_lib import *
import sqlite3, datetime
restart = len(sys.argv) < 2; rig = Rig('r2life-rpage%d' % restart)
try:
    rig.start(); x = rig.launch('claude', 'start\nSAY the walrus of old'); rig.has(x, 'walrus of old', 40); rig.settled(x); rig.end(x, 10); rig.stop(); f = file_of(rig, 'claude', 'walrus of old')
    db = sqlite3.connect(rig.root + '/data/chats.db'); now = int(time.time() * 1000)
    for c in range(240):
        id = str(uuid.uuid4()); at = now + 20 + c; iso = datetime.datetime.fromtimestamp(at / 1000, datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%S.%f')[:-3] + 'Z'
        row = db.execute('INSERT INTO chats (session_id, provider, cwd, seq, revision, created_at, updated_at) VALUES (?,?,?,?,?,?,?)', (id, 'acp', rig.project, 9, 1, at, at)).lastrowid
        db.execute('INSERT INTO items (chat, id, seq, kind, at, body) VALUES (?,?,?,?,?,?)', (row, 1, 1, 'assistant_text', iso, json.dumps({'text': 'the walrus', 'message_id': 'm', 'timestamp': iso})))
    db.commit(); db.close(); time.sleep(1); rig.start(); hits(rig, 'walrus'); time.sleep(.5); hits(rig, 'walrus')
    outside(rig, 'claude', f, 'later\nSAY nothing special'); time.sleep(.5)   # within 5 s of the last look: the search does not see it yet
    got, cur, n = [], None, 0
    while True:
        r = rig.http('GET', '/search?limit=100&q=walrus' + ('&cursor=' + cur if cur else ''))[1]; got += [h['session_id'] for h in r['results']]; cur = r.get('next'); n += 1
        print('   page', n, len(r['results']), 'x there', x in got, r.get('incomplete'), (cur or '')[:60], flush=True)
        if n == 2:
            time.sleep(6); hits(rig, 'zzz'); time.sleep(1.5)
            if restart: rig.stop(); rig.start()
        if not cur: break
    print('   a new search has it', bool(hits(rig, '"walrus of old"', x)[0])); bad('x never listed') if x not in got else None
finally: over(rig)
