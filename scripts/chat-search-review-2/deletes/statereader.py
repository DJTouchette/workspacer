#!/usr/bin/env python3
"""Another program reads state.db (a backup) while a chat is deleted: is its text out of state.db-wal afterwards?   statereader.py ENGINE HOME"""
from breaklib import *
engine, base = sys.argv[1:]; home = os.path.abspath(base) + '-sr%d' % os.getpid(); env = copy(base, home)
e = Engine(engine, home, env); time.sleep(2); sid = sid_of(home, 9); gone = {('chat', 9)}
c = sqlite3.connect('file:%s/data/state.db?mode=ro' % home, uri=True, isolation_level=None); c.execute('BEGIN'); c.execute('SELECT COUNT(*) FROM sessions').fetchone()
r = e.get('/sessions/%s/forget' % sid, {}); out = {'while it reads': scan(home, gone) or 'clean'}; c.execute('COMMIT'); c.close()
for w in (2, 30): time.sleep(w); out['%d s after' % w] = scan(home, gone) or 'clean'
bench.spawn(e, 'copilot', str(__import__('uuid').uuid4()), 'something'); time.sleep(6); out['after another chat'] = scan(home, gone) or 'clean'
e.get('/sessions/%s/forget' % sid_of(home, 11), {}); time.sleep(1); out['after another delete'] = scan(home, gone) or 'clean'
e.stop(); out['stopped'] = scan(home, gone) or 'clean'; say(delete=r[0], **out); shutil.rmtree(home)
