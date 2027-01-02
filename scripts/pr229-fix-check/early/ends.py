#!/usr/bin/env python3
"""A. Ends of a terminal's turn that no hook tells of: the row has to be at its prompt soon, and the next message arrives.
   ends.py <case>
compact-400 compact-500 compact-529   /compact that fails (the last two after Claude's own retries, 3 of them)
compact-esc compact-empty compact-hook   canceled; nothing to compact; refused by a PreCompact hook
int-first int-tool int-text   interrupted before the first word, in a tool, in the text (esc- for the key instead of the signal)
...-kill ...-update   the same with the engine away at the interrupt; fail-kill fail-update: an API error then
Prints the CLI's own status over time, and the last rows if it sticks."""
from lib import *


case = sys.argv[1]; parts = case.split('-'); what, kind = parts[0], parts[1]; away = parts[2] if len(parts) > 2 else parts[1] if what == 'fail' else None
hook = {'hooks': {'PreCompact': [{'hooks': [{'type': 'command', 'command': 'echo refused-by-hook >&2; exit 2'}]}]}} if kind == 'hook' else None
rig = ERig('ends-' + case + '-' + (sys.argv[2:] or ['1'])[0], retries=3, settings=hook)



try:
    rig.start(); s = S(rig, 'aa', 'pty')
    if kind == 'empty': s.id = rig.launch('claude', None, transport='pty'); rig.watch(s.id); time.sleep(3)
    else: s.begin(); rig.watch(s.id); [s.turn() for _ in range(2)]
    time.sleep(1); began = time.time(); done = None
    if what == 'compact':
        if kind.isdigit(): rig.compacts(fail=int(kind))
        if kind == 'esc': rig.compacts(wait=30)
        rig.say(s.id, '/compact'); rig.note('/compact')
        if kind == 'esc': time.sleep(4); rig.esc(s.id)
    elif what == 'fail':
        w, t = s.prompt(['WAIT 3']); rig.say(s.id, 'ask-%s\nRETRY 400 9\nWAIT 3\nSAY said-%s' % (w, w)); time.sleep(.15); rig.down(away, 3)
    else:
        w, t = s.prompt({'first': ['WAIT 20'], 'tool': ['TOOL sleep 20'], 'text': ['PIECES 60', 'SLOW 20']}[kind]); rig.say(s.id, t); rig.note('sent ' + w); time.sleep(3)
        if away: rig.kill() if away == 'kill' else rig.stop(); time.sleep(.5); rig.type_in(b'\x1b'); time.sleep(3); rig.start(); rig.note('up')
        elif what == 'esc': rig.esc(s.id)
        else: rig.interrupt(s.id)
    own = lambda: rig.says and rig.says[-1][2].get('status') == 'idle' and rig.says[-1][0] > began
    at = time.time(); time.sleep(.3); until(own, 90, .05); free = max([t for t, f, v in rig.says if v.get('status') == 'idle'] or [0])
    ok = until(lambda: rig.row(s.id).get('mode') == 'input', 20, .05) is True; rig.settle_at = time.time(); time.sleep(.2)
    back = max([t for t, m, *_ in rig.seen if m == 'input'] or [0]); print('  free at %.1f (its own word), row at its prompt at %.1f' % (free - rig.began, back - rig.began))
    say_(ok, 'at its prompt again', rig.row(s.id).get('mode')); print('  chat ends', str(rig.chat(s.id)[-3:])[:600]); last = rig.last_rows()
    rig.story(began - 1)
    if not ok or '-v' in sys.argv:
        for r in last: print('  ROW', r[:3000])
    time.sleep(.5); rig.compacts(); rig.arrives(s); rig.arrives(s)
finally: finish(rig, case)
