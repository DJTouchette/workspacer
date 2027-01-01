#!/usr/bin/env python3
"""A fork builds on its source's file. Something is done to the source, then the whole chat of the fork is settled: is the
part they share still there, once and in order?   share.py <stream|pty> <what> [at: forked at the third message]
what: back (the source goes back to before the fork), more (turns), compact, forget (the source is deleted in History), gone (its rollout is not there),
gone-again (not there, and there again), cut (cut in the middle), none"""
from hist_lib import *
t, what = sys.argv[1:3]; r = HistRig('share-' + '-'.join(sys.argv[2:]), t); FO = 'CALL view_image {"path": "/m-fo-%d.png"}\n'
x = lambda l: [i for i in l if 'm-fo-' not in i[1] or i[0] == 'user_message']; look = lambda: x(plain(whole(r, f)))
try:
    r.start(); id = r.first()
    for q in (2, 3, 4): r.turn(id, 'Q%d b\n%sTOOL echo m-%d\nSAY end-%d' % (q, FO % q, q, q), 'end-%d' % q)
    r.http('POST', '/sessions/%s/model' % id, {'model': 'gpt-5.1-codex-mini'})
    f = r.bus('launch.fork', dict({'sessionId': id}, **({'atMessageId': r.mid(id, 'Q3')} if 'at' in sys.argv else {})))['sessionId']; time.sleep(2); r.settled(f)
    r.turn(f, 'Q5 c\nTOOL echo m-5\nSAY end-5', 'end-5'); a = look(); print('fork  ', show(a, 40)); src = rollouts(r, thread_of(r, id)); keep = {p: open(p, 'rb').read() for p in src}
    if what == 'back': r.bus('sessions.revert', {'sessionId': id, 'userMessageId': r.mid(id, 'Q2')}); time.sleep(1); r.turn(id, 'Q8 s\nTOOL echo m-8\nSAY end-8', 'end-8')
    if what == 'more': r.turn(id, 'Q8 s\nTOOL echo m-8\nSAY end-8', 'end-8')
    if what == 'compact': r.http('POST', '/sessions/%s/compact' % id, {}); time.sleep(3); r.turn(id, 'Q8 s\nSAY end-8', 'end-8')
    if what == 'forget': r.end(id); time.sleep(1); print('forget', r.bus('sessions.forget', {'sessionId': id})); print('files left', [os.path.exists(p) for p in src])
    if what.startswith('gone'): r.end(id); [os.remove(p) for p in src]
    if what == 'cut': r.end(id); [open(p, 'wb').write(keep[p][:len(keep[p]) // 3]) for p in src]
    if what in ('gone', 'cut', 'gone-again'):   # Codex can't go back here
        r.end(f); r.stop(); forget_place(r); r.start(); time.sleep(1); check('%s: the whole chat is settled' % what, lost(a, look())); print('fork  ', show(look(), 40)); r.restart(); check('%s: again' % what, lost(a, look()))
        if what == 'gone-again': [open(p, 'wb').write(keep[p]) for p in src]; r.restart(); time.sleep(1); print(r.bus('sessions.importChats', {})); time.sleep(4); check('the file is back', lost(a, look())); w = plain(whole(r, f)); print('fork  ', show(w, 40)); check('once', lost([], x(w)))
        print([l[:260] for l in open(r.root + '/serve.log') if 'WARN' in l and 'hat' in l][:4]); done(r); sys.exit()
    # a turn taken back, and a kill in the next: the place is no good any more
    r.turn(f, 'Q6 d\nSAY end-6', 'end-6'); print('back', str(r.bus('sessions.revert', {'sessionId': f, 'userMessageId': r.mid(f, 'Q6')}))[:60]); time.sleep(1.5); check('%s: gone back' % what, lost(a, look())); print('fork  ', show(look(), 40))
    r.say(f, 'Q7 e\nTOOL echo m-7\nWAIT 3\n%sSAY end-7' % (FO % 7)); time.sleep(1.2); r.restart(); r.has(f, 'end-7', 30); r.settled(f); time.sleep(.5); check('%s: a turn with a kill' % what, lost(a, look())); print('fork  ', show(look(), 40))
    if what == 'gone-again': [open(p, 'wb').write(keep[p]) for p in src]
    r.end(f); time.sleep(1); check('stopped', lost(a, look())); r.restart(); time.sleep(1); check('up again', lost(a, look())); r.resume(f); r.turn(f, 'Q9 g\nSAY end-9', 'end-9'); check('resumed, a turn', lost(a, look())); w = plain(whole(r, f)); print('fork  ', show(w, 40))
    if what not in ('gone', 'cut', 'forget'): r.end(f); time.sleep(1); r.anew(); check('all of an import is there', lost(x(plain(whole(r, f))), w)); check('once', lost([], x(w)))
    print([l[:260] for l in open(r.root + '/serve.log') if 'WARN' in l and 'hat' in l][:4]); done(r)
finally: r.close()
