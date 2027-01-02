#!/usr/bin/env python3
"""A long message from the app to a Claude terminal: how the chat shows it, and whether it goes out twice or is said to be missing when the engine is
killed (or the session ended) right behind it.   longsend.py lines|chars|short rest|took|answered|now|end|busy|hand [run]
rest: a plain turn, then a restart. took: kill -9 as soon as Claude wrote the prompt down. answered: at its answer. now: right behind the 200.
hand: pasted and entered by a person, with the title and the search of History. busy: it waits for the end of a turn, and the kill comes as soon as Claude has it. end: the session is ended as soon as Claude has it."""
from lib import *
import urllib.parse
size, then = sys.argv[1:3]; rig = ERig('long-%s-%s-%s' % (size, then, sys.argv[-1]), retries=3)
LINES = {'lines': ['line %d of it' % i for i in range(9)], 'chars': ['x' * 1100], 'short': []}[size]
def prompts(w): return [t for t in rows() if 'ask-' + w in t]
def rows():
    out = []
    for f in glob.glob(rig.home + '/.claude/projects/*/*.jsonl'):
        for l in open(f):
            try: r = json.loads(l)
            except ValueError: continue
            if r.get('type') == 'user' and not r.get('isMeta'): c = (r.get('message') or {}).get('content'); out.append(c if isinstance(c, str) else '\n'.join(p.get('text') or '' for p in c or []))
    return out
def look(when):
    chat = rig.chat(s.id); mine = [str(x) for k, x in chat if 'user' in k and 'ask-' + w in str(x)]; notes = [str(x) for k, x in chat if re.search(r'Claude (may not have got|did not get|stopped before)', str(x))]
    short = lambda x: re.sub(r'x{50,}', 'x...x', x)[:330]
    say_(len(mine) == 1, '%s: in the chat once' % when, [len(mine)] + [short(x) for x in mine]); print('     shown: %r' % [short(x) for x in mine]); say_(all('pasted_content' not in x for x in mine), '%s: shown without the <pasted_content> lines' % when); say_(not notes, '%s: nothing says it is missing' % when, notes)
    say_(len(prompts(w)) == 1, '%s: Claude got it once' % when, [len(prompts(w))] + [short(x) for x in prompts(w)]); print('     row %s, unsent in state.db: %s' % (rig.row(s.id).get('mode'), unsent()))
def unsent():
    try:
        c = sqlite3.connect('file:%s/data/state.db?mode=ro' % rig.root, uri=True); t = [x for x, in c.execute("select name from sqlite_master where type='table' and name like '%unsent%'")]; out = [(x, c.execute('select count(*) from ' + x).fetchone()[0]) for x in t]; c.close(); return out
    except sqlite3.Error as e: return repr(e)
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); rig.watch(s.id); s.turn(); time.sleep(1)
    if then == 'busy': w0, t = s.prompt(['WAIT 5']); rig.say(s.id, t); time.sleep(1.5)
    w, text = s.prompt(LINES + (['WAIT 4'] if then in ('took', 'busy', 'end') else [])); 
    if then == 'hand': rig.raw(s.id, b'\x1b[200~' + text.encode() + b'\x1b[201~'); time.sleep(.5); rig.raw(s.id, b'\r')
    else: print('  told', rig.say(s.id, text))
    if then in ('took', 'busy', 'end', 'answered'): until(lambda: prompts(w), 20, .004)
    if then == 'answered': until(lambda: any('said-' + w in l and '"type":"assistant"' in l for l in rig.last_rows(8)), 20, .004)
    if then in ('took', 'busy', 'answered', 'now'): rig.kill(); rig.note('killed'); time.sleep(1.5); rig.start(); rig.note('up')
    elif then == 'end': rig.end(s.id); rig.note('ended')
    if then == 'hand' or then == 'rest':                           # and as the first message of a session: its title
        time.sleep(3); f = S(rig, 'ff', 'pty'); fw, ft = f.prompt(LINES); f.id = rig.launch('claude', ft, transport='pty'); rig.has(f.id, 'said-' + fw, 30); time.sleep(2)
        def titles(when):
            st, h = rig.http('GET', '/history'); h = h if isinstance(h, list) else h.get('sessions', []); print('     %s, History: %s' % (when, [(r.get('id', r.get('session_id'))[:8], {k: str(v)[:110] for k, v in r.items() if k in ('title', 'name', 'first_message', 'first_prompt', 'preview', 'summary', 'last_message', 'snippet') and v}) for r in h])); print('     %s, rows: %s' % (when, [{k: str(v)[:110] for k, v in rig.row(x).items() if k in ('title', 'name', 'first_prompt', 'last_prompt', 'last_message') and v} for x in (s.id, f.id)]))
            for q in ('ask-' + fw, 'pasted_content', 'line 4 of it', 'ask-' + w): st, r = rig.http('GET', '/search?q=' + urllib.parse.quote(q)); print('     %s, search %r: %s' % (when, q, re.sub(r'x{50,}', 'x...x', json.dumps(r))[:420]))
            print('     %s, first message in the chat: %r' % (when, [re.sub(r'x{50,}', 'x...x', str(x))[:200] for k, x in rig.chat(f.id) if 'user' in k]))
        titles('live')
    time.sleep(8); look('at once'); rig.restart(hard=False); time.sleep(4); look('after a restart'); then in ('hand', 'rest') and titles('after a restart')
    if then == 'end': v, u = s.prompt(); rig.launch('claude', u, resume=s.id, transport='pty'); until(lambda: prompts(v), 20); time.sleep(3); look('resumed')
    else: v, u = s.prompt(); rig.say(s.id, u); until(lambda: prompts(v), 20); time.sleep(3); look('a message later')
    print('  hook:', [repr(p.get('prompt'))[:120] for t, e, p in rig.hooks() if e == 'UserPromptSubmit' and 'ask-' + w in str(p.get('prompt'))])
finally: finish(rig, 'longsend ' + ' '.join(sys.argv[1:3]))
