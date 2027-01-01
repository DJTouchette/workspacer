"""A session moved to another machine by 46100a6b3 (main words it the same), then both machines updated: is the brief in that saved chat still
found as the user's words?   moved_old.py"""
import rig as rigmod
from linked_lib import *
new = rigmod.BIN; rigmod.BIN = rigmod.S + '/bin/head/dev'; pair = Pair('movedold'); a, b = pair.a, pair.b
try:
    pair.start(); pair.known(); s = a.launch('codex', 'quokka question of mine\nTOOL echo toolword\nSAY quokka answer'); a.has(s, 'quokka answer'); a.settled(s)
    p = {'sessionId': s, 'to': 'b', 'brief': 'digest', 'project': b.project, 'fullAccess': True}; a.bus('sessions.moveCheck', p); m = a.bus('sessions.move', p)['moveId']; row = lambda: next(x for x in a.bus('sessions.moves')['moves'] if x['moveId'] == m)
    until(lambda: row()['state'] in ('done', 'stopped', 'cancelled'), 90); n = row()['newSessionId']; until(lambda: b.items(n), 30); b.settled(n); time.sleep(2)
    for r in (a, b): r.stop()
    rigmod.BIN = new; a.start(); b.start(); pair.linked(); time.sleep(15)
    for q in ('"continue the work of an agent"', '"its notes"', '"tool shell"', 'toolword', 'quokka'): print(repr(q), [(h['kind'], h['session_id'] == n, h['snippet'][:90]) for h in b.bus('sessions.search', {'query': q})['results']])
    print('end of that message:', repr(b.items(n)[0]['text'][-80:]))
finally: pair.close()
