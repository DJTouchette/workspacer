#!/usr/bin/env python3
"""Search inside the longest chat, by search word; median of 9.  findq.py ENGINE HOME (see find.py)"""
import sys, os, time, statistics
sys.path.insert(0, os.environ.get('SPEED_KIT', '/tmp/claude-0/s/685939380405/scratchpad/kit/speed'))
from bench import Engine, db
e = Engine(sys.argv[1], sys.argv[2])
try:
    time.sleep(12); sid = db(sys.argv[2]).execute("SELECT c.session_id FROM chats c JOIN items i ON i.chat=c.rowid GROUP BY c.rowid ORDER BY COUNT(*) DESC LIMIT 1").fetchone()[0]
    out = []
    for q in ('needle', 'session', 'zzqxv', 'session%20store', 'strasse', '%22session%20store%22'):
        ms = []
        for _ in range(9): t = time.time(); r = e.raw('/sessions/%s/find?q=%s' % (sid, q)); ms.append((time.time() - t) * 1000)
        out.append('%s %d ms (%d B)' % (q, statistics.median(ms), len(r[2])))
    print(sys.argv[1].split('/')[-3], '; '.join(out))
finally: e.stop()
