#!/usr/bin/env python3
"""The engine is killed right after a fork was asked for: does the fork's agent know what its chat shows?
   forkkill.py <stream|pty> <seconds> [fork|forkat|resume (a stopped session is resumed instead)|new (a session's first start)]"""
from hist_lib import *
t, wait = sys.argv[1], float(sys.argv[2]); what = (sys.argv[3:] or ['fork'])[0]; r = HistRig('forkkill-%s-%s' % (wait, what), t)
def side(i):
    try: return thread_of(r, i)
    except (OSError, KeyError): return None
try:
    r.start(); id = r.first(); r.turn(id, 'Q2 b\nTOOL echo m-2\nSAY end-2', 'end-2')
    if what == 'resume': r.end(id); time.sleep(1); r.launch('codex', None, resume=id, transport=t); f = id
    else: f = r.bus('launch.fork', dict({'sessionId': id}, **({'atMessageId': r.mid(id, 'Q2')} if what == 'forkat' else {})))['sessionId']
    time.sleep(wait); print('thread of it at the kill', side(f)); r.restart(); time.sleep(3); r.settled(f, 10); print('mode', r.row(f).get('mode'), 'thread', side(f), 'source', thread_of(r, id)); print('chat', show(plain(whole(r, f))))
    if r.row(f).get('mode') in (None, 'stopped'): r.resume(f); print('resumed: thread', side(f))
    at = len(r.requests()); r.say(f, 'Q3 c\nSAY end-3'); ok = r.has(f, 'end-3', 30); r.settled(f); m = [re.findall(r'^Q(\d+) ', y, re.M) for x in r.requests(at) for role, y in x['turns'] if role == 'user']; m = [q for l in m for q in l]
    want = ['1', '3'] if what == 'forkat' else ['1', '2', '3']; check('%s, killed %.1f s after it: what the agent knows' % (what, wait), '' if m == want else '      %s, its chat shows %s; files %s' % (m, show(plain(whole(r, f)), 20), [os.path.basename(x)[-41:-6] for x in rollouts(r)])); judge(r, [id, f]); done(r)
finally: r.close()
