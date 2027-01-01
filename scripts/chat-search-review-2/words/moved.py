"""A session continued on another machine ("Continue on another machine", sessions.move): what Workspacer writes as its first
user message there, and what search says of it.   moved.py"""
from linked_lib import *
pair = Pair('moved'); a, b = pair.a, pair.b
try:
    pair.start(); pair.known()
    s = a.launch('codex', 'quokka question of mine\nTOOL echo $((40+2))-tooltrap\nSAY quokka answer'); a.has(s, 'quokka answer'); a.settled(s)
    for brief in ('digest', 'summary'):
        p = {'sessionId': s, 'to': 'b', 'brief': brief, 'project': b.project, 'fullAccess': True}
        a.bus('sessions.moveCheck', p); m = a.bus('sessions.move', p)['moveId']; row = lambda: next(x for x in a.bus('sessions.moves')['moves'] if x['moveId'] == m)
        until(lambda: row()['state'] in ('done', 'stopped', 'cancelled'), 90); n = row().get('newSessionId'); until(lambda: b.items(n), 30); time.sleep(3)
        print(brief, row()['state'], [(i['kind'], str(i.get('text'))[:230]) for i in b.items(n)][:2])
        print('   THE MESSAGE', repr(b.items(n)[0]['text'])[:2500])
        for q in ('quokka', 'exec_command', 'echo', '42-tooltrap', 'tooltrap', '"continue the work of an agent"', '"uncommitted change"', '"its notes"'):
            r = a.bus('sessions.search', {'query': q, 'linked': True}); print('   ', repr(q), [(h.get('hub', ''), h['kind'], h['provider'], h['session_id'] == n, h['snippet'][:100]) for h in r['results']])
        s = a.launch('codex', 'quokka question of mine\nTOOL echo $((40+2))-tooltrap\nSAY quokka answer'); a.has(s, 'quokka answer'); a.settled(s)
finally: pair.close()
