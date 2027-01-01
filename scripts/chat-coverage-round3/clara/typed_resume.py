#!/usr/bin/env python3
"""`/resume <conversation>` typed in a Claude terminal.  typed_resume.py first|back|other
first: the first thing in a fresh terminal, of a conversation begun by hand;
back: to the conversation before a /clear, by way of another; other: to another Workspacer session's."""
from clib import *
mode = sys.argv[1]; rig = CRig('clara-resume-%s-%s' % (mode, BUILD)); CLI = CLIS + '/claude'


def hand(*args):
    r = subprocess.run([CLI, '--dangerously-skip-permissions', '--model', 'opus', *args], env=rig.env(), cwd=rig.project, capture_output=True, text=True, timeout=60, stdin=subprocess.DEVNULL); return (r.stdout + r.stderr)[-200:]


def typed(s, id):
    was = s.file(); rig.say(s.id, '/resume ' + id); until(lambda: s.file() != was, 15); time.sleep(2); rig.settled(s.id)
    print('     after /resume: row', s.file(), rig.rowdb(s.id)['earlier_transcripts'] if 'earlier_transcripts' in rig.rowdb(s.id) else '', [w for w in s.words()][-8:], flush=True)


def shows(s, when, want, lacks=()):
    until(lambda: all(w in s.words() for w in want), 8); now = s.words()
    say_(all(now.count(w) == 1 for w in want) and not any(w in now for w in lacks), '%s: %s' % (s.name, when), 'chat %s, should have once %s, none of %s' % (now, want, list(lacks)))


try:
    rig.start()
    if mode == 'first':
        h = str(uuid.uuid4()); print(hand('-p', '--session-id', h, 'ask-hand-01x\nSAY said-hand-01x')); old = ['ask-hand-01x', 'said-hand-01x']
        s = S(rig, 'aa', 'pty'); s.id = rig.launch('claude', None, transport='pty'); rig.settled(s.id); time.sleep(1); typed(s, h)
        s.mem = list(old); s.turn(); new = s.chat; shows(s, 'running', new); rig.restart(); time.sleep(2); shows(s, 'engine killed and up', new)
        s.end(); shows(s, 'stopped', new); s.resume(); shows(s, 'resumed', s.chat); print('chat now', s.words())
    if mode == 'back':
        s = S(rig, 'aa', 'pty').begin(); s.turn(); s.fail(); first, mem = s.file(), list(s.mem); s.clear(); s.turn(); second = s.file(); m2 = list(s.mem)
        typed(s, first); s.mem = mem; s.turn(); s.right('back in the first'); print([(k, str(t)[:60]) for k, t in rig.chat(s.id)]); rig.restart(); time.sleep(2); s.right('killed'); s.turn(); print(s.cost()); m1 = list(s.mem)
        typed(s, second); s.mem = m2; s.turn(); s.right('back in the second'); m2 = list(s.mem); print(s.cost())
        s.end(); s.right('stopped'); s.resume(); s.right('resumed'); s.clear(); s.turn(); s.right('cleared again'); typed(s, first); s.mem = m1; s.turn(); s.right('in the first again')
        s.end(); s.right('stopped again'); rig.restart(); s.right('and up'); s.resume(); s.right('and resumed'); print(s.cost(), rig.files())
    if mode == 'other':
        a = S(rig, 'aa', 'pty').begin(); b = S(rig, 'bb', 'pty').begin(); b.turn()
        typed(a, b.file()); a.mem = list(b.mem); bwas = list(b.chat); a.turn(); shows(a, 'has its own', a.chat); b.right('the other is as it was (or has the new words)')
        b.mem = [None]; b.turn(check=False); print('a', a.words()); print('b', b.words()); print(rig.files())
        a.end(); b.end(); time.sleep(1); print('a', a.words()); print('b', b.words()); rig.restart(); print('a', a.words(), rig.rowdb(a.id)); print('b', b.words()); a.resume(); print('a', a.words())
finally: done(rig)
