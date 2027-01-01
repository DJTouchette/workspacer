#!/usr/bin/env python3
"""The engine dies in a turn of Codex. As it joins it again the rollout at that path ends in the middle (the whole one,
which Codex goes on writing, lies beside it, as while something copies or syncs it), and is whole again after one turn
more, or as long as it was with zeros at its end. Is the chat right then, and does it go on right?
   own_cut.py <cut|line|zeros|gone> [stream|pty]"""
from settle_lib import *
kind = sys.argv[1]; t = (sys.argv[2:] or ['stream'])[0]; r = CodyRig('own-%s-%s' % (kind, t))
def turn(q, text=''): r.say(id, 'Q%d x\nTOOL echo m-%d\n%sSAY end-%d' % (q, q, text, q)); r.has(id, 'end-%d' % q, 40); r.settled(id); time.sleep(.8)
def words(): return [(k, x.strip()) for k, x in shape(r, id) if k in 'UCOA']
def lacks(had, now): return [x for x in had if not any(x[0] == y[0] and y[1].startswith(x[1][:8]) for y in now)]
try:
    r.start(); id = r.launch('codex', 'Q1 x\nTOOL echo m-1\nSAY end-1', transport=t); r.has(id, 'end-1', 40); r.settled(id); time.sleep(.6)
    turn(2); turn(3); f = rollouts(r)[0]
    r.say(id, 'Q4 x\nTOOL echo m-4\nSLOW 8\nSAY ' + ' '.join('v%d' % i for i in range(30)) + ' end-4'); r.has(id, 'v5 ', 40); had = words(); r.kill()
    data = open(f, 'rb').read(); n = len(data) * 55 // 100; n = data.rindex(b'\n', 0, n) + (1 if kind == 'line' else 30); os.rename(f, f + '.whole')
    if kind != 'gone': open(f, 'wb').write(data[:n] + bytes(len(data) - n if kind == 'zeros' else 0))
    r.start(); r.has(id, 'end-4', 40); r.settled(id); time.sleep(1); now = words(); check('%s %s: joined, nothing is lost' % (kind, t), '' if not lacks(had, now) else '      lost %s' % lacks(had, now)); had = now
    turn(5); now = words(); check('%s %s: a turn more, nothing is lost' % (kind, t), '' if not lacks(had, now) and now[-1][1] == 'end-5' else '      lost %s, ends %s' % (lacks(had, now), now[-3:]))
    os.replace(f + '.whole', f); turn(6); print('whole again, a turn more', words()[-4:])
    r.restart(); time.sleep(1); turn(7); r.end(id); time.sleep(1); had = steady(r, id); judge(r, id, had, '%s %s: the file is whole again, the chat is as an import' % (kind, t)); panics(r); print('%d bad' % len(bad))
finally: r.close()
