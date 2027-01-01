#!/usr/bin/env python3
"""Two Claude terminals in one folder on an older version: a turn in each, /clear in one (or `both`), a turn there unless
`unsaid`; then the version under test takes over while they run (`first`: they were begun and cleared on the version
under test before that). Does a chat show words of the other one, has one lost saved words, and where does a resume go on?
   two_terminals.py c27|d86 [both] [unsaid] [first]
Right: no word of the other one, in the chat or in the agent's memory; `bb`, which was not cleared, knows all it said."""
from clib_here import *
old = sys.argv[1]; both, unsaid, first = ('both' in sys.argv), ('unsaid' in sys.argv), ('first' in sys.argv); NEWBIN = rig_module.BIN; rig = CRig('twoterms-%s-%s' % ('-'.join(sys.argv[1:]), BUILD))
def swap(b): rig.kill(); rig_module.BIN = b; rig.start(); time.sleep(3); [rig.settled(s.id, 6) for s in ss]
def say(s, resume=False):
    """A word; what the agent knew with it."""
    w, t = s.prompt(); rig.launch('claude', t, resume=s.id, transport='pty') if resume else rig.say(s.id, t); ok = until(lambda: any(r['answer'].get('text') == 'said-' + w for r in rig.requests()), 25)
    if not ok: return None
    rig.has(s.id, 'said-' + w, 5); rig.settled(s.id, 6); s.chat += ['ask-' + w, 'said-' + w]; r = [r for r in rig.requests() if r['answer'].get('text') == 'said-' + w][-1]; return [x for role, y in r['turns'] for x in words(role, y)][:-1]
def other(s, ws): return [w for w in ws if '-%s-' % s.name not in w]
def look(when):
    for s in ss: now = s.words(); say_(not other(s, now), '%s, %s: no word of another one' % (s.name, when), now); print('     %s has %s of %d words' % (s.name, len([w for w in s.chat if w in now]), len(s.chat)))
try:
    rig_module.BIN = NEWBIN if first else '/home/user/rev/bin/' + old; rig.start(); ss = [S(rig, n, 'pty') for n in ('aa', 'bb')]
    for s in ss: w, t = s.prompt(); s.id = rig.launch('claude', t, transport='pty'); rig.has(s.id, 'said-' + w); rig.settled(s.id); s.chat = ['ask-' + w, 'said-' + w]
    if first: [(s.clear(), say(s)) for s in ss]; time.sleep(1); saved = {s.name: s.words() for s in ss}; swap('/home/user/rev/bin/' + old); rig_module.BIN = '/home/user/rev/bin/' + old
    for s in ss[:2 if both else 1]: rig.say(s.id, '/clear'); time.sleep(4)
    if not unsaid:
        for s in ss:
            try: print('  on %s, %s said one more:' % (old, s.name), say(s))
            except Refused as e: print('  on %s, %s is refused: %s' % (old, s.name, str(e)[-60:]))
    for s in ss: print('  on %s the row of %s is in' % (old, s.name), (rig.rowdb(s.id)['transcript_path'] or '-')[-41:-28], 'its id', s.id[:8], s.words())
    swap(NEWBIN); look('taken over')
    if first: [say_(all(w in s.words() for w in saved[s.name]), s.name + ': what was saved before is there', [s.words(), saved[s.name]]) for s in ss]
    for s in ss:
        rig.end(s.id); time.sleep(.7)
        try: knew = say(s, resume=True)
        except Refused as e: knew = None; print('   refused', str(e)[-100:])
        say_(knew is not None and not other(s, knew), '%s resumed: its agent knows nothing of the other' % s.name, knew); own = [w for w in s.chat[:-2] if w in (knew or [])]
        (say_ if s.name == 'bb' and not both and not first else lambda ok, what, why='': print('     %s %s: %s' % ('yes ' if ok else 'no  ', what, why)))(own == s.chat[:-2], '%s resumed: it knows all it said' % s.name, 'knew %s, said %s' % (knew, s.chat[:-2]))
    look('resumed'); rig.stop(); rig.start(); time.sleep(.5); look('restarted'); print('files', {k[:8]: v for k, v in rig.files().items()}); print(len([r for r in rig.http('GET', '/sessions')[1]]), 'sessions')
finally: done(rig)
