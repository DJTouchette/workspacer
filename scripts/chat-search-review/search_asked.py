"""Questions with answers, and a refusal with a note: found once, now and after a kill.  search_asked.py"""
from rig import *
rig = Rig('search-asked'); S = lambda q: [(h['kind'], h['snippet'][:70], h['item']) for h in rig.bus('sessions.search', dict(query=q))['results']]
hide = lambda o: json.dumps(o).replace('q', '\\u0071').replace('w', '\\u0077').replace('b', '\\u0062')
def pending(s, kind, wait=30):
    end = time.time() + wait
    while time.time() < end:
        p = rig.row(s).get('pending')
        if p and p['kind'] == kind: return p
        time.sleep(.2)
try:
    rig.start(); s = rig.launch('claude', 'SAY hello', skipPermissions=False); rig.has(s, 'hello', 40); rig.settled(s)
    rig.say(s, 'CALL AskUserQuestion ' + hide({'questions': [{'question': 'Which quokka?', 'header': 'Qhead', 'multiSelect': False, 'options': [{'label': 'wombat', 'description': 'bandicoot'}, {'label': 'bettong', 'description': 'x'}]}]}))
    print('asked', bool(pending(s, 'question')), 'while open', S('quokka')); print(rig.bus('sessions.answer', {'sessionId': s, 'answers': ['a bilby please']})); rig.settled(s, 15)
    rig.say(s, 'TOOL touch zz-file'); p = pending(s, 'approval'); print('approval', bool(p))
    if p:
        for a in ({'decision': 'deny', 'reason': 'numbatnote no'}, {'decision': 'deny', 'message': 'numbatnote no'}, {'decision': 'deny', 'note': 'numbatnote no'}):
            try: print(rig.bus('sessions.approve', dict(a, sessionId=s))); break
            except Exception as e: print('deny', str(e)[:200])
    time.sleep(2)
    for phase in ('live', 'killed', 'indexed'):
        for w in ['quokka', 'qhead', 'bilby', 'wombat', 'bandicoot', 'numbatnote', 'AskUserQuestion']: print(phase, w, S(w))
        if phase == 'live': rig.restart()
        elif phase == 'killed': time.sleep(12)
    print([str(i)[:260] for i in rig.items(s) if i['kind'] == 'decision'])
finally: rig.close()
