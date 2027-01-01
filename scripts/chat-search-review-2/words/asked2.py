"""A question an agent asked with its answer, and a refusal with a note: whose words are they?  asked2.py [codex|opencode|copilot]"""
import sys
from rig import *
p = sys.argv[1] if len(sys.argv) > 1 else 'opencode'; rig = Rig('asked2-' + p); S = lambda q: [(h['kind'], h['provider'], h['snippet'][:70]) for h in rig.bus('sessions.search', dict(query=q))['results']]
hide = lambda o: json.dumps(o).replace('k', '\\u006b')
Q = {'questions': [{'question': 'Which quokka?', 'header': 'kheader', 'options': [{'label': 'kwombat', 'description': 'kbandicoot'}, {'label': 'kbettong', 'description': 'x'}]}]}
def pending(s, wait=30):
    end = time.time() + wait
    while time.time() < end:
        if rig.row(s).get('pending'): return rig.row(s)['pending']
        time.sleep(.3)
try:
    rig.start(); s = rig.launch(p, 'SAY hello', **({'yolo': False} if p == 'opencode' else {'skipPermissions': False})); rig.has(s, 'hello', 150); rig.settled(s)
    call = {'opencode': 'CALL question ' + hide(Q), 'copilot': 'CALL ask_user ' + hide({'question': 'Which quokka?', 'choices': ['kwombat', 'kbettong']}), 'codex': 'CALL request_user_input ' + hide({'questions': [dict(Q['questions'][0], id='q1')]})}[p]
    rig.say(s, call); a = pending(s); print('pending', str(a)[:300]); 
    if a and a['kind'] == 'question': print('while open', S('quokka')); print(rig.bus('sessions.answer', {'sessionId': s, 'answers': ['a bilby please']})); rig.settled(s, 15)
    for phase in ('live', 'killed'):
        for w in ('quokka', 'kheader', 'bilby', 'kwombat', 'kbandicoot'): print(phase, w, S(w))
        if phase == 'live': rig.restart()
    print([str(i)[:300] for i in rig.items(s) if i['kind'] in ('decision', 'tool_use', 'tool_result')])
finally: rig.close()
