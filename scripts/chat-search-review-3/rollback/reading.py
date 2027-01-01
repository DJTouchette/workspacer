"""The row of `reading` for a file that ended the engine twice, as r3 writes it (far = the greatest number), on older engines and back: is the chat read again, and what says so?
   reading.py      source kit/env.sh first"""
import sys, states
from lib import *
home = states.copy(states.FILES, 'reading'); names = states.needles(home); sid, n = next((s, n) for s, n in names.items() if n == 50)
e = Engine(NEW, home); e.stop()
c = sqlite3.connect(home + '/data/chats.db'); c.execute("DELETE FROM chats WHERE session_id=?", (sid,)); c.execute("INSERT OR REPLACE INTO reading VALUES (?, 2, 0)", (sid,)); c.commit(); c.close()
def look(v, label, post=False):
    e = Engine(v, home)
    if post: print('   POST /chats/import', e.get('/chats/import', {})[0])
    e.until(lambda: not (e.search('needle3') or {}).get('incomplete') if v != 'main' else time.sleep(12) or True, 40); time.sleep(3)
    f = e.search('needle%d' % n); st = e.get('/chats/import')[1]
    print('%-22s row %s; %s; shown items %s; search finds it %s, incomplete %s; import says failed %s' % (label, [(t, 'MAX' if x == 2**63 - 1 else x) for t, x in db(home).execute('SELECT times, far FROM reading WHERE chat=?', (sid,))], 'chat saved' if db(home).execute('SELECT 1 FROM chats WHERE session_id=?', (sid,)) else 'no chat',
        len(e.items(sid)) if isinstance(e.items(sid), list) else e.items(sid), isinstance(f, dict) and any(h['session_id'] == sid for h in f.get('results', [])), isinstance(f, dict) and f.get('incomplete'), [x['why'] for x in st.get('failed', [])] if isinstance(st, dict) else str(st)[:60]), flush=True)
    e.stop()
look(NEW, 'r3'); look(NEW, 'r3 again'); look('head', 'head'); look(NEW, 'r3'); look('pr3', 'pr3'); look(NEW, 'r3'); look('main', 'main'); look(NEW, 'r3'); look(NEW, 'r3, asked', True); look('head', 'head'); look(NEW, 'r3')
kill_all(home); shutil.rmtree(home)
