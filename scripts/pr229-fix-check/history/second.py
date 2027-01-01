#!/usr/bin/env python3
"""A second Codex on the thread of a session that runs here.   second.py <stream|pty> <turn|back|inturn|exec|away>
turn: it says something while ours waits; back: it takes our last turn back; inturn: it says something while ours works; exec: `codex exec resume`; away: back and a turn while the engine is dead"""
from hist_lib import *
t, what = sys.argv[1:3]; r = HistRig('second-' + what, t); FO = 'CALL view_image {"path": "/m-fo-%d.png"}\n'; chat = lambda: plain(whole(r, id))
try:
    r.start(); id = r.first(); r.turn(id, 'Q2 b\n%sTOOL echo m-2\nSAY end-2' % (FO % 2), 'end-2'); r.turn(id, 'Q3 c\nSAY end-3', 'end-3'); th = thread_of(r, id); a = chat()
    if what == 'inturn': r.say(id, 'Q4 d\nTOOL echo m-4\nWAIT 8\nSAY end-4'); time.sleep(1.5)
    if what == 'away': r.kill()
    if what == 'exec': p = subprocess.run([rig_module.CLIS + '/codex', 'exec', 'resume', th, '--yolo', 'Q8 z\nTOOL echo m-8\nSAY end-8'], env=r.env(), cwd=r.project, capture_output=True, timeout=60, text=True, stdin=subprocess.DEVNULL); print((p.stdout + p.stderr)[-200:])
    else:
        o = Outside(r, th)
        if not o.is_in: o.close(); print('a second Codex is refused'); sys.exit()
        if what in ('back', 'away'): o.back('Q3 c')
        print('turn', str(o.turn('Q8 z\nTOOL echo m-8\nSAY end-8'))[:150]); o.close()
    if what == 'away': r.start()
    time.sleep(2); print('then  ', show(chat(), 30)); r.has(id, 'end-4', 20 if what == 'inturn' else 0); r.settled(id)
    r.say(id, 'Q5 e\nTOOL echo m-5\nWAIT 3\n%sSAY end-5' % (FO % 5)); time.sleep(1.2); r.restart(); r.has(id, 'end-5', 30); r.settled(id); time.sleep(.5); print('joined', show(chat(), 30)); r.restart(); time.sleep(2); print('killed', show(chat(), 30))
    r.end(id); time.sleep(1); b = chat(); print('ended ', show(b, 30)); r.resume(id); r.turn(id, 'Q6 f\nSAY end-6', 'end-6'); print('last  ', show(chat(), 30)); q = r.requests()[-1]; print('the agent knows', [x for role, y in q['turns'] if role == 'user' for x in re.findall(r'^Q(\d+) ', y, re.M)])
    if what in ('turn', 'inturn', 'exec'): check('ours is all there', lost(a, chat()))
    check('each once', lost([], [i for i in chat()])); print('files', [(os.path.basename(p)[-50:-6], [q for k, x in of_file(r, p) if k == 'U' for q in [x[:3]]]) for p in rollouts(r)]); judge(r, [id], ' '.join(sys.argv[1:])); print('import', show(chat(), 30)); done(r)
finally: r.close()
