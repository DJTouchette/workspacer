#!/usr/bin/env python3
"""A Codex chat is forked, the source goes on, goes back, and its file is bad as the engine joins the fork in a turn and as
the fork is opened after that. Does the fork keep what it had, and has nothing of what the source did since?
   fork_base.py <none|gone|cut|zeros> [stream|pty]"""
from settle_lib import *
kind = (sys.argv[1:] or ['gone'])[0]; t = (sys.argv[2:] or ['pty'])[0]; r = CodyRig('fbase-%s-%s' % (kind, t))
def turn(id, q): r.say(id, 'Q%d x\nTOOL echo m-%d\nSAY end-%d' % (q, q, q)); r.has(id, 'end-%d' % q, 40); r.settled(id); time.sleep(.6)
def mid(id, q): return next(i.get('uuid') or i.get('message_id') for i in r.items(id) if i['kind'] == 'user_message' and re.search(r'Q%d ' % q, i['text']))
def see(id, what, qs):
    now = [(k, x) for k, x in shape(r, id) if k in 'UCOA']; got = ' '.join(k + m.group(1) for k, x in now for m in [re.search(r'(?:Q|m-|end-|^w)(\d+)', x)] if m); want = ' '.join(k + str(q) for q in qs for k in 'UCOA')
    check('%s %s: %s' % (kind, t, what), '' if got == want else '      has   %s\n      wants %s' % (got, want))
def spoil(f):
    os.rename(f, f + '.away')
    data = open(f + '.away', 'rb').read(); n = len(data) * 45 // 100
    if kind in ('cut', 'zeros'): open(f, 'wb').write(data[:n] + bytes(len(data) - n if kind == 'zeros' else 0))
def mend(f): os.replace(f + '.away', f)
try:
    r.start(); a = r.launch('codex', 'Q1 x\nTOOL echo m-1\nSAY end-1', transport=t); r.has(a, 'end-1', 40); r.settled(a); time.sleep(.6)
    for q in (2, 3): turn(a, q)
    had = set(rollouts(r)); b = r.bus('launch.fork', {'sessionId': a})['sessionId']; r.settled(b, 30); time.sleep(1)
    turn(b, 11); see(b, 'forked', [1, 2, 3, 11]); turn(a, 4)
    if t == 'stream': r.bus('sessions.revert', {'sessionId': a, 'userMessageId': mid(a, 3)}); time.sleep(1); turn(a, 5)
    f = sorted(had)[0]; print([os.path.basename(x)[-75:] for x in rollouts(r)], [(rows(x)[0]['payload'].get('history_base') or {}).get('end_byte_offset') for x in rollouts(r)])
    r.say(b, 'Q12 x\nTOOL echo m-12\nSLOW 6\nSAY w12 ' + ' '.join('v%d' % i for i in range(24)) + ' end-12'); r.has(b, 'v3 ', 40); r.kill()
    if kind != 'none': spoil(f)
    r.start(); r.has(b, 'end-12', 20); r.settled(b, 20); time.sleep(1); print('mode', r.row(b).get('mode')); r.stop()
    r.start(); steady(r, b); now = [x for k, x in shape(r, b) if k == 'U']; print('opened while it is bad', [x[:4] for x in now]); check('%s %s: bad, nothing is lost or of the source' % (kind, t), '' if [x.split()[0] for x in now] == ['Q1', 'Q2', 'Q3', 'Q11', 'Q12'] else '      has %s' % now)
    r.stop()
    if kind != 'none': mend(f)
    r.start(); had_ = steady(r, b); see(b, 'the file is whole again', [1, 2, 3, 11, 12]); see(a, 'the source', [1, 2, 5] if t == 'stream' else [1, 2, 3, 4]); judge(r, b, had_, '%s %s: as an import' % (kind, t)); panics(r); print('%d bad' % len(bad))
finally: r.close()
