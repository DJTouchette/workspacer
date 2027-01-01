"""A child whose answer quotes one of Workspacer's closing lines on a line of its own: is the parent's "Worker finished" then the user's
words?   quoting.py   (the real hub, parent and child; also a harmless answer of several lines)"""
from rig import *
rig = Rig('quoting'); S = lambda q, s: [(h['kind'], h['snippet'][:70]) for h in rig.bus('sessions.search', dict(query=q))['results'] if h['session_id'] == s]
ANS = {'harmless': ['first line zqharm', '', 'last <b>line</b> >>> x'], 'quotes': ['The report I got ended with this line:', 'and spawn further work with spawn-agent if useful.', 'zqquot is what I did after it', 'and more'], 'long': ['zqlong word'] + ['line %d of a long answer' % n for n in range(900)]}
try:
    rig.start()
    for name, lines in ANS.items():
        p = rig.launch('codex', 'parent here\nSAY ready'); rig.has(p, 'ready'); rig.settled(p)
        rig.say(p, 'CALL spawn_agent ' + json.dumps({'provider': 'codex', 'cwd': rig.project, 'message': '\n'.join('SAY ' + l for l in lines)}) + '\nSAY spawned'); rig.has(p, 'spawned', 40); end = time.time() + 30
        while time.time() < end and not any('[fleet]' in str(i.get('text')) and i['kind'] == 'user_message' for i in rig.items(p)): time.sleep(.3)
        rig.settled(p); time.sleep(2); t = [i['text'] for i in rig.items(p) if i['kind'] == 'user_message' and '[fleet]' in i['text']]
        print(name, 'got', len(t), 'report(s) of', [len(x) for x in t], '; search "worker finished":', S('"worker finished"', p), 'own word:', S({'harmless': 'zqharm', 'quotes': 'zqquot', 'long': 'zqlong'}[name], p))
finally: rig.close()
