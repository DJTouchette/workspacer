#!/usr/bin/env python3
"""A compaction and an engine killed in a turn.   compact.py <stream|pty> <case>
before: compacted by hand, then the turn with the kill.  after: right behind that turn.  during: killed while it compacts
auto: Codex compacts by itself in the turn; killed before | in | behind that (auto-before, auto-in, auto-behind, auto-twice)"""
from hist_lib import *
t, case = sys.argv[1:3]; r = HistRig('compact-' + case, t); FO = 'CALL view_image {"path": "/m-fo-%d.png"}\n'
slow = lambda s: open(r.log + '.slow', 'w').write(str(s))
def compact(): 
    s = r.http('POST', '/sessions/%s/compact' % id, {}); print('compact', s); r.settled(id); r.until(lambda: any(k == 'compaction' for k, _ in plain(whole(r, id))), 15)
def joined(q, kill=1.3): r.say(id, 'Q%d x\nTOOL echo m-%d1\nWAIT 3\n%sTOOL echo m-%d2\nSLOW 2\nSAY a b c d end-%d' % (q, q, FO % q, q, q)); time.sleep(kill); r.restart(); r.has(id, 'end-%d' % q, 40); r.settled(id); time.sleep(.5)
try:
    r.start(); id = r.first()
    if case == 'before': compact(); joined(2)
    if case == 'after': joined(2); compact(); joined(3)
    if case == 'during':
        slow(5); import threading; h = threading.Thread(target=lambda: print('compact', *[str(x)[:150] for x in [r.http('POST', '/sessions/%s/compact' % id, {})]]), daemon=True)
        def safe():
            try: h.run()
            except Exception as e: print('compact cut', type(e).__name__)
        threading.Thread(target=safe, daemon=True).start(); time.sleep(2); r.restart(); time.sleep(6); r.settled(id); slow(0); joined(2)
    if case.startswith('auto'):
        slow(4 if case != 'auto-behind' else 0)
        r.say(id, 'Q2 x\nTOOL echo m-21\nWAIT 2\n%sBIG 262000\nTOOL echo m-22\nWAIT 3\n%sTOOL echo m-23\nSLOW 2\nSAY a b c d end-2' % (FO % 2, FO % 3))
        def summed(): return sum(any('CONTEXT CHECKPOINT' in y for _, y in x['turns'][-1:]) for x in r.requests())
        if case in ('auto-before', 'auto-twice'): time.sleep(1); r.restart()
        if case in ('auto-in', 'auto-twice'): print('compacting', r.until(summed)); time.sleep(.7); r.restart()
        if case == 'auto-behind': print('compacting', r.until(summed)); time.sleep(1); r.restart()
        r.has(id, 'end-2', 40); r.settled(id); time.sleep(.5); print('compactions', summed()); slow(0); joined(3)
    print(show(plain(whole(r, id)))); w = judge(r, [id], ' '.join(sys.argv[1:])); why, gone, _ = compare(r, id, want=[x for x in of_file(r, rollouts(r, r.thread(id).get('thread'))[-1]) if 'SUMMARY-' not in x[1]], items=[i for i in whole(r, id) if i['kind'] != 'compaction']); check('by the file', why); print('import', show(plain(whole(r, id)))); done(r)
finally: r.close()
