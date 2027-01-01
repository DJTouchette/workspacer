#!/usr/bin/env python3
"""One of the three files of a Codex thread that went back twice is deleted for good. The chat goes on: three more turns,
in each of which the engine dies and joins again, one that is taken back, and the machine goes off in the last one. Does
the chat have every word once, in order, and nothing that was taken back?   gone_for_ever.py <nth=1> [pty|stream]"""
from settle_lib import *
nth = int((sys.argv[1:] or [1])[0]); t = (sys.argv[2:] or ['pty'])[0]; r = CodyRig('ever-%d-%s' % (nth, t))
def mid(q): return next(i.get('uuid') or i.get('message_id') for i in r.items(id) if i['kind'] == 'user_message' and re.search(r'Q%d ' % q, i['text']))
def turn(q): r.say(id, 'Q%d x\nTOOL echo m-%d\nSAY end-%d' % (q, q, q)); r.has(id, 'end-%d' % q, 40); r.settled(id); time.sleep(.6)
def back(q): r.bus('sessions.revert', {'sessionId': id, 'userMessageId': mid(q)}); time.sleep(1.2)
def words(): return [(k, x.strip()) for k, x in shape(r, id) if k in 'UCOA']
def of(q, slow=0): return [('U', 'Q%d x TOOL echo m-%d' % (q, q)), ('C', 'm-%d' % q), ('O', 'm-%d' % q), ('A', 'end-%d' % q)]
def see(what, qs):
    now = words(); got = [(k, int(m.group(1))) for k, x in now for m in [re.search(r'(?:Q|m-|end-|^w)(\d+)', x)] if m]; want = [(k, q) for q in qs for k in 'UCOA']
    check('file %d gone, %s: %s' % (nth, t, what), '' if got == want else '      has   %s\n      wants %s' % (' '.join(k + str(q) for k, q in got), ' '.join(k + str(q) for k, q in want)))
try:
    r.start(); id = r.launch('codex', 'Q1 x\nTOOL echo m-1\nSAY end-1', transport=t); r.has(id, 'end-1', 40); r.settled(id); time.sleep(.6)
    turn(2); turn(3); back(3); turn(4); turn(5); back(5); turn(6); f = rollouts(r); see('before', [1, 2, 4, 6]); os.rename(f[nth], f[nth] + '.away'); all_ = [1, 2, 4, 6]
    for q in (7, 8, 9):
        r.say(id, 'Q%d x\nTOOL echo m-%d\nSLOW 5\nSAY w%d ' % (q, q, q) + ' '.join('v%d' % i for i in range(20)) + ' end-%d' % q); r.has(id, 'v3 ', 40); r.kill(); time.sleep(1); r.start(); r.has(id, 'end-%d' % q, 30); r.settled(id, 30); time.sleep(.5); all_.append(q); see('joined in turn %d (%s)' % (q, r.row(id).get('mode')), all_)
    turn(10); print('back:', end=' ')
    try: back(10)
    except Exception as e: print('refused', str(e)[:200]); all_.append(10)
    see('one taken back', all_)
    turn(11); all_.append(11); see('a turn more', all_); r.end(id); time.sleep(1); r.restart(); steady(r, id); see('opened again', all_); r.restart(); steady(r, id); see('and again', all_)
    os.rename(f[nth] + '.away', f[nth]); r.restart(); steady(r, id); see('all files there', all_); panics(r)
    had = steady(r, id); judge(r, id, had, 'as an import'); print('%d bad' % len(bad))
finally: r.close()
