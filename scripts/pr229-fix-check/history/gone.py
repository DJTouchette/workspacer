#!/usr/bin/env python3
"""Words that were taken back, and then a file of the thread, or of the fork's source, is missing for good: do they stay gone?
   gone.py <stream|pty> <case> [hack: the place is lost too]
own: a chat went back twice, and its earlier files are removed   first: back to the first message (the new file names no other), the earlier removed
src: a fork of a chat that went back; the source's files are removed   srcback: and the fork goes back itself before, into the shared part
out: gone back outside, and the earlier files removed before the engine reads it   forget: the source is deleted in History   last: its newest file is removed"""
from hist_lib import *
t, case = sys.argv[1:3]; r = HistRig('gone-' + '-'.join(sys.argv[2:]), t); FO = 'CALL view_image {"path": "/m-fo-%d.png"}\n'
says = lambda i: [re.sub(r'\D.*', '', x[1:], flags=re.S) for k, x in plain(whole(r, i)) if k == 'user_message']; ends = lambda i: [x[4:] for k, x in plain(whole(r, i)) if k == 'assistant_text' and x.startswith('end-')]
def turn(i, q): r.turn(i, 'Q%d b\n%sTOOL echo m-%d\nSAY end-%d' % (q, FO % q, q, q), 'end-%d' % q)
def back(i, q): r.bus('sessions.revert', {'sessionId': i, 'userMessageId': r.mid(i, 'Q%d ' % q)}); time.sleep(1)
def look(i, want, when): got = (says(i), ends(i)); w = ([str(x) for x in want],) * 2; check('%s: %s' % (case, when), '' if got == w else '      want %s\n      got  %s\n      %s' % (w[0], got, show(plain(whole(r, i)), 24)))
try:
    r.start(); id = r.first(); [turn(id, q) for q in (2, 3, 4)]; f = id
    if case in ('own', 'last', 'out'): back(id, 4); turn(id, 5); back(id, 3); turn(id, 6); want = [1, 2, 6]
    if case == 'first': back(id, 1); turn(id, 5); want = [5]
    if case in ('src', 'srcback', 'forget'): back(id, 3); turn(id, 5); f = r.bus('launch.fork', {'sessionId': id})['sessionId']; time.sleep(2); turn(f, 7); want = [1, 2, 5, 7]
    if case == 'srcback': back(f, 5); turn(f, 8); want = [1, 2, 8]
    look(f, want, 'before'); th = thread_of(r, f); [r.end(i) for i in {id, f}]; time.sleep(1); look(f, want, 'ended')
    if case == 'out': r.stop(); o = Outside(r, th); o.back('Q6 b'); o.turn('Q9 o\nSAY end-9'); o.close(); want = [1, 2, 9]
    mine = rollouts(r, th); files = {'own': mine[:-1], 'first': mine[:-1], 'out': mine[:-1], 'last': mine[-1:], 'forget': []}.get(case, rollouts(r, thread_of(r, id)))
    if case == 'forget': print(r.bus('sessions.forget', {'sessionId': id})); print('left', [os.path.exists(x) for x in rollouts(r)])
    if case != 'out': r.stop()
    for x in files: os.remove(x)
    print('removed', len(files), 'of', len(files) + len(rollouts(r))); 'hack' in sys.argv and forget_place(r); r.start(); look(f, want, 'without them'); r.http('POST', '/chats/import', {}); time.sleep(4); look(f, want, 'imported'); r.restart(); look(f, want, 'again')
    try: r.launch('codex', None, resume=f, transport=t); time.sleep(3); print('resumed', r.row(f).get('mode')); r.say(f, 'Q10 x\nSAY end-10'); ok = r.has(f, 'end-10', 15); print('answers', ok); ok and look(f, want + [10], 'resumed'); r.end(f); time.sleep(1); ok or print(show(plain(whole(r, f))[-2:]))
    except Refused as e: print('resume refused', str(e)[:200])
    r.restart(); time.sleep(1); g = says(f); check('%s: nothing came back' % case, '' if not set(g) - {str(x) for x in want} - {'10'} else '      %s' % g); done(r)
finally: r.close()
