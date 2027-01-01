#!/usr/bin/env python3
"""other_ways.py foreign | ownid
foreign: two terminals under c27, the first cleared; p4 puts its words into the
second's chat and saves that; then H_NEXT: does anything double, go or move?
ownid: the claude that is started does not take the session's id (a wrapper of
the user's drops --session-id); a turn, a /clear, a turn; H_NEXT=c27 = control."""
from hlib import *
how = sys.argv[1]; rig = CRig('ways-%s-%s-%s' % (how, OLDER, NEXT)); N = {}
def look(s, when): got = chat_words(rig, s.id); print('    LOOK', s.name, when, '| lost', [w for w in s.chat if w not in got], '| foreign', [w for w in got if w not in s.chat], '| twice', sorted({w for w in got if got.count(w) > 1}), '| order', [w for w in s.chat if w in got] == [w for w in got if w in s.chat], flush=True)
try:
    if how == 'ownid':
        w = rig.root + '/bin/claude-mine'; open(w, 'w').write('#!/bin/bash\nout=(); while [ $# -gt 0 ]; do if [ "$1" = --session-id ]; then shift 2; else out+=("$1"); shift; fi; done\nexec %s/claude "${out[@]}"\n' % CLIS); os.chmod(w, 0o755)
        c = json.load(open(rig.config + '/config.yaml')); c['agents']['binaries']['claude'] = w; json.dump(c, open(rig.config + '/config.yaml', 'w'))
    use(OLDER); rig.start(); a = S(rig, 'aa', 'pty').begin(); N[a.id] = 'A'; ss = [a]
    if how == 'foreign': b = S(rig, 'bb', 'pty').begin(); N[b.id] = 'B'; b.turn(); ss.append(b)
    time.sleep(2); keys(rig, a.id, '/clear'); time.sleep(4); typed(a); time.sleep(2)
    if how == 'foreign': typed(b); time.sleep(3)
    name_all(rig, N); show(rig, N, 'older'); [look(s, 'older') for s in ss]
    for s in ss: rig.http('POST', '/sessions/%s/signal' % s.id, {'signal': 'SIGKILL'})
    time.sleep(33); rig.stop()
    for v in (['p4'] if how == 'foreign' else []) + [NEXT, NEXT]: use(v); rig.start(); import_all(rig); time.sleep(1); show(rig, N, v); [look(s, v) for s in ss]; rig.stop()
    rig.start()
    for s in ss:
        w, x = s.prompt(); s.chat += ['ask-' + w, 'said-' + w]
        try: rig.launch('claude', x, resume=s.id, transport='pty'); print(rig.has(s.id, 'said-' + w, 30))
        except Refused as e: print('resume refused', str(e)[:200])
        time.sleep(2); look(s, 'resumed'); r = [r for r in rig.requests() if r['answer'].get('text') == 'said-' + w]; print('KNEW', s.name, [v for p, q in r[-1]['turns'] for v in words(p, q)] if r else None)
    panics(rig)
finally: done(rig)
