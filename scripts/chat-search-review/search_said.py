"""Live messages as people and agents write them: dashes, emoji, markdown, 1 MB,
questions with answers, refusals with a note.  search_said.py"""
from rig import *; import search_oracle as o
rig = Rig('search-said'); S = lambda q, **p: [(h['kind'], h['snippet'][:60], h['session_id'] == s) for h in rig.bus('sessions.search', dict(query=q, **p))['results']]
try:
    rig.start(); s = rig.launch('claude', 'SAY hello'); rig.has(s, 'hello', 40); rig.settled(s)
    def say(t, wait): rig.say(s, t); ok = rig.has(s, wait, 40); rig.settled(s); return ok
    say('SAY the re\u2011run of non\u2011blocking I/O \u2014 state\u2010of\u2010the\u2010art, 10\u202f000 rows, soft\u00adware, I \u2764 it, **flaky** `parse_row()` test, zero\u200bwidth, \u2026 done1', 'done1')
    big = 'start-aardvark ' + ('lorem ipsum %s ' * 1) % '' + ' '.join('w%d' % n for n in range(120000)) + ' end-zebra'
    print('1 MB message', len(big)); rig.say(s, 'SAY bigdone\n' + big); print('answered', rig.has(s, 'bigdone', 60)); rig.settled(s)
    for q in ['re-run', 'non-blocking', 'state-of-the-art', '10 000', 'software', '\u2764\ufe0f', '"flaky parse_row"', 'flaky parse_row', 'parse_row()', 'zerowidth', '"I/O — state"', '...', 'start-aardvark', 'end-zebra', 'w119999', 'w60000', 'aardvark zebra']: print('%-22r' % q, S(q))
    q = {'questions': [{'question': 'Which quokka do you want?', 'header': 'Marsupial', 'multiSelect': False, 'options': [{'label': 'Big wombat', 'description': 'large numbat'}, {'label': 'Small', 'description': 'tiny'}]}]}
    rig.say(s, 'CALL AskUserQuestion ' + json.dumps(q)); end = time.time() + 30
    while time.time() < end and not rig.row(s).get('pending'): time.sleep(.3)
    row = rig.row(s); print('pending', json.dumps(row.get('pending'))[:400])
    try: print(rig.bus('sessions.answer', {'sessionId': s, 'answers': {'Which quokka do you want?': 'a bilby please'}}))
    except Exception as e: print('answer', e)
    json.dump(row, open(rig.root + '/row.json', 'w')); rig.settled(s, 15)
    for phase in ('live', 'restarted'):
        for w in ['quokka', 'marsupial', 'bilby', 'wombat', 'numbat']: print(phase, w, S(w))
        if phase == 'live': rig.restart()
    print([(i['kind'], str(i)[:200]) for i in rig.items(s)][-5:])
finally: rig.close()
