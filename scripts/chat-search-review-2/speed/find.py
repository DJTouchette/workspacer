#!/usr/bin/env python3
"""Searching inside one chat (/sessions/:id/find), and 8 searches over all chats at once.  find.py ENGINE HOME
HOME: bench.py ENGINE HOME init; gen.py saved HOME --chats 200 --mb 60 --long 20000,60000"""
import sys, os, time, json, concurrent.futures as cf
sys.path.insert(0, os.environ.get('SPEED_KIT', '/tmp/claude-0/s/685939380405/scratchpad/kit/speed'))
from bench import Engine, db, spread, index_state
e = Engine(sys.argv[1], sys.argv[2])
try:
    while index_state(sys.argv[2]).get('behind') != 0: time.sleep(.5)
    time.sleep(3); rows = db(sys.argv[2]).execute("SELECT c.session_id, COUNT(*) n FROM chats c JOIN items i ON i.chat=c.rowid WHERE c.agent_id='' GROUP BY 1 ORDER BY n DESC").fetchall()
    for sid, n in rows[:3] + [min(rows, key=lambda r: abs(r[1] - 400))]:
        ms = []
        for q in ('needle', 'session store', 'zzqxv', 'strasse', 'needle') * 3: t = time.time(); s = e.raw('/sessions/%s/find?q=%s' % (sid, q.replace(' ', '%20')))[0]; ms.append((time.time() - t) * 1000)
        print(json.dumps(dict(items=n, status=s, find=spread(ms))), flush=True)
    with cf.ThreadPoolExecutor(8) as p: print('8 searches at once', spread([r[0] for r in p.map(lambda n: e.search('session store'), range(64))]), 'alone', spread([e.search('session store')[0] for _ in range(20)]))
finally: e.stop()
