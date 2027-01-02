#!/usr/bin/env python3
"""Does the engine's memory keep growing?  memgrow.py BIN HOME [SECONDS 90] [what: open,history,search,find]
HOME indexed. One line every 15 s: anonymous memory, and how often each was asked."""
import sys, time, random
from bench import Engine, db
e, secs = Engine(sys.argv[1], sys.argv[2]), int(sys.argv[3]) if len(sys.argv) > 3 else 90
what = (sys.argv[4] if len(sys.argv) > 4 else 'open,history,search').split(',')
ids = [r[0] for r in db(sys.argv[2]).execute("SELECT session_id FROM chats WHERE agent_id='' ORDER BY rowid")]
random.seed(1)


def anon():
    for l in open('/proc/%d/smaps_rollup' % e.p.pid):
        if l.startswith('Anonymous:'):
            return round(int(l.split()[1]) / 1e3)


t, next_, n = time.time(), 0, 0
while time.time() - t < secs:
    if time.time() - t >= next_:
        print(round(time.time() - t), 's', anon(), 'MB', n, 'rounds', flush=True)
        next_ += 15
    sid = random.choice(ids)
    if 'open' in what: e.get('/sessions/%s/conversation?limit=60' % sid)
    if 'history' in what: e.get('/history?limit=20')
    if 'search' in what: e.search('needle%d' % (n % 1900))
    if 'find' in what: e.get('/sessions/%s/find?q=needle' % sid)
    n += 1
time.sleep(20)
print('quiet for 20 s:', anon(), 'MB')
e.stop()
