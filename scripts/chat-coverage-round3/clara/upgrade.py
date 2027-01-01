#!/usr/bin/env python3
"""A Claude that runs while Workspacer is updated from 27cf9aa59: /clear before
the update, after it, both; then a stop and a resume.   upgrade.py stream|pty"""
from clib import *
t = sys.argv[1]; rig = CRig('clara-upgrade-' + '-'.join(sys.argv[1:])); use = lambda b: setattr(rig_module, 'BIN', '/home/user/rev/bin/' + b)
try:
    use('c27'); rig.start(); ss = {k: S(rig, n, t) for k, n in (('none', 'aa'), ('before', 'bb'), ('after', 'cc'), ('both', 'dd'))}
    for k, s in ss.items():
        s.begin(); s.turn()
        if k in ('before', 'both'): s.clear(); s.turn()
    for k, s in ss.items(): print(k, rig.row(s.id).get('mode'), s.words(), [x[-12:] for x in [s.file()]], s.id[:8])
    print({k[:8]: v for k, v in rig.files().items()}); rig.kill(); use((sys.argv[2:] or ['new'])[0]); rig.start(); time.sleep(3)
    for k, s in ss.items(): s.right('updated, /clear ' + k)
    for k, s in ss.items():
        s.turn()
        if k in ('after', 'both'): s.clear(); s.turn()
    for k, s in ss.items(): s.right('a turn on, /clear ' + k); 'earlier_transcripts' in (rig.rowdb(s.id) or {}) and print({a: str(b).replace(rig.home, '')[-130:] for a, b in rig.rowdb(s.id).items()})
    print(len(rig.http('GET', '/sessions')[1]), 'sessions'); [print('    ', r['session_id'][:8], r.get('transport'), r.get('mode'), r.get('user_prompts'), [w for k, t in rig.chat(r['session_id']) for w in words(k, str(t))]) for r in rig.http('GET', '/sessions')[1]]
    for k, s in ss.items(): s.end(); s.resume(); s.right('stopped and resumed, /clear ' + k)
    print({k[:8]: v for k, v in rig.files().items()})
finally: done(rig)
