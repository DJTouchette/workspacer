"""One item of every kind in a saved chat, each with a word of its own: which are found and as whose, before and after the index;
then parts: a 300-message chat with holes in its ids and a 400 KB message, every message searched by its own word.  kinds.py"""
import sqlite3, glob, datetime
from rig import *; import search_oracle as o
rig = Rig('kinds'); S = lambda q: rig.bus('sessions.search', dict(query=q, limit=100))
T = '2026-12-30T10:00:00.000Z'
K = [('user_message', {'text': 'kwaa'}), ('assistant_text', {'text': 'kwab'}), ('reasoning', {'item_id': 'r', 'text': 'kwac'}), ('tool_use', {'id': 't', 'name': 'kwad', 'input': {'command': 'kwad'}}), ('tool_result', {'tool_use_id': 't', 'content': 'kwae', 'is_error': False}),
     ('assistant_notice', {'text': 'kwaf', 'notice': True}), ('command_output', {'output': 'kwag'}), ('plan', {'steps': [{'step': 'kwah', 'status': 'pending'}]}), ('slash_command', {'name': 'kwai', 'args': 'kwaj'}), ('model_switch', {'model': 'kwak'}),
     ('user_message', {'text': 'This session is being continued from a previous conversation that ran out of context. kwal'}), ('user_message', {'text': '<local-command-stdout>kwam</local-command-stdout>'}), ('user_message', {'text': '<bash-input>kwan</bash-input>'}), ('user_message', {'text': '<bash-stdout>kwao</bash-stdout>'}), ('user_message', {'text': '<environment_context>kwap'}),
     ('decision', {'subject': 'question', 'outcome': 'answered', 'questions': [{'question': 'kwaq agent asks', 'answer': 'kwar user answers'}]}), ('decision', {'subject': 'approval', 'outcome': 'denied', 'tool': 'kwas', 'summary': 'kwat', 'note': 'kwau'}), ('user_message', {'text': '[fleet] session:abc (Tests) says:\nkwav by an agent'})]
try:
    rig.start(); s = rig.launch('acp', 'SAY first'); rig.has(s, 'first', 40); time.sleep(1); rig.stop(); path = glob.glob(rig.root + '/data/*chats.db')[0]; db = sqlite3.connect(path); at = int(time.time() * 1000) - 9 * 86400000
    def chat(n): id = str(uuid.uuid4()); return id, db.execute('INSERT INTO chats (session_id, provider, cwd, seq, revision, created_at, updated_at) VALUES (?,?,?,?,?,?,?)', (id, 'claude', rig.project, n, 1, at, at)).lastrowid
    a, ra = chat(900)
    for n, (k, b) in enumerate(K, 1): db.execute('INSERT INTO items (chat, id, seq, kind, at, body) VALUES (?,?,?,?,?,?)', (ra, n * 7, n * 7, k, T, json.dumps(dict(b, timestamp=T))))
    c, rc = chat(99999); ids = []
    for n in range(300):
        i = n * 5 + (n // 64) * 1000 + 1; ids.append(i); text = 'zulu%03dx' % n + (' filler words here' * 25000 + ' endbig' if n == 150 else ' short')
        db.execute('INSERT INTO items (chat, id, seq, kind, at, body) VALUES (?,?,?,?,?,?)', (rc, i, i, 'assistant_text' if n % 2 else 'user_message', T, json.dumps({'text': text, 'timestamp': T})))
    db.commit(); db.close(); rig.start()
    for phase in ('unindexed', 'indexed'):
        if phase == 'indexed': print('indexed', o.until_indexed(rig, 60))
        print(phase); 
        for l in 'abcdefghijklmnopqrstuv':
            hits = [(h['kind'], h['snippet'][:40]) for h in S('kwa' + l)['results']]; print('   kwa' + l, next(k for k, b in K if 'kwa' + l in str(b)), hits)
        bad = [n for n in range(300) if [h['item'] for h in S('zulu%03dx' % n)['results']] != [ids[n]]]; print('   own word of 300 messages: wrong', bad, 'endbig', [h['item'] for h in S('endbig')['results']] == [ids[150]])
        r = S('zulu'); print('   zulu', [(h['item'], h.get('more')) for h in r['results']], r.get('incomplete'))
finally: rig.close()
