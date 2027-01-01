#!/usr/bin/env python3
"""A conversation begun by hand (with a /clear-ed part, a failed turn), gone on
with in Workspacer; /clear there, stop, resume, fork, import.   outside.py stream|pty"""
from clib import *
t = sys.argv[1]; rig = CRig('clara-outside-%s-%s' % (t, BUILD))
hand = lambda *a: subprocess.run([CLI, '--dangerously-skip-permissions', '--model', 'opus', *a], env=rig.env(), cwd=rig.project, capture_output=True, text=True, timeout=60, stdin=subprocess.DEVNULL).stdout.strip()
try:
    h = str(uuid.uuid4()); rig.start(); p = Hand(rig, '--session-id', h); print(p.ask(1)); time.sleep(1); p.type('FAIL 400'); time.sleep(3); print(p.ask(2)); time.sleep(1); p.quit()
    old = ['ask-hand-01x', 'said-hand-01x', 'ask-hand-02x', 'said-hand-02x']; o = rig.bus('sessions.outside', {})['conversations']; print(len(o), 'outside')
    go = lambda: rig.bus('launch.continueOutside', {'provider': 'claude', 'id': h, 'skipPermissions': True, 'transport': t})['sessionId']
    s = S(rig, 'aa', t); s.chat, s.mem, s.errors = list(old), list(old), 1; print(o); s.id = go(); rig.settled(s.id); time.sleep(1.5); s.transport = rig.row(s.id).get('transport'); print(s.transport, rig.rowdb(s.id), s.cost())
    s.right('continued'); s.turn(); s.right('a turn'); s.clear(); s.turn(); s.right('cleared'); print(rig.rowdb(s.id), s.cost()); s.end(); s.right('stopped'); rig.restart(); s.right('up'); s.resume(); s.right('resumed'); s.clear(); s.turn(); s.right('cleared again')
    print('by hand, meanwhile:', hand('-p', '--resume', h, 'ask-hand-03x\nSAY said-hand-03x')); s.turn(); s.right('the original went on'); s.end(); s.resume(); s.right('resumed again'); print(s.cost())
    z = S(rig, 'zz', t); z.chat, z.mem, z.errors = old + ['ask-hand-03x', 'said-hand-03x'], old + ['ask-hand-03x', 'said-hand-03x'], 1; z.id = go(); rig.settled(z.id); time.sleep(1.5); z.transport = rig.row(z.id).get('transport'); z.clear(); z.turn(); z.right('continued, /clear as the first thing'); z.end(); rig.restart(); z.right('up'); z.resume(); z.right('resumed'); print(rig.rowdb(z.id))
    f = S(rig, 'ff', 'stream'); f.chat, f.mem, f.errors = list(s.chat), list(s.mem), 1; f.id = rig.bus('launch.fork', {'sessionId': s.id})['sessionId']; rig.settled(f.id); time.sleep(1.5); f.right('fork'); f.turn(); f.clear(); f.turn(); f.end(); f.resume(); f.right('fork cleared, resumed')
    s.end(); z.end(); f.end(); was = {x: x.words() for x in (s, z, f)}; rig.stop(); rig.drop_chats(); rig.start(); time.sleep(1)
    for x in (s, z): x.right('imported')
    print('the fork imported', f.words())
finally: done(rig)
