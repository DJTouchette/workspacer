#!/usr/bin/env python3
"""Text older versions left in state.db: gone after the update, also after going back and forward again?
  backforth.py NEW HOME OLD RUN,RUN (numbers)     HOME: gen_cjk.py files. OLD, NEW, OLD, NEW, NEW; each OLD deletes 30 chats while it imports and 5 agents write; looked for before and after each NEW"""
import uuid
from statelib import *
new, base, old, runs = sys.argv[1:]
for no in map(int, runs.split(',')):
    home = os.path.abspath(base) + '-bf%d-%d' % (os.getpid(), no); env = copy(base, home)
    c = sqlite3.connect(state(home)); c.execute('PRAGMA secure_delete=ON')
    for sid, path in c.execute('SELECT id, transcript_path FROM sessions').fetchall():
        kind = '/.claude/' if '/.claude/' in path else '/.codex/'; c.execute('UPDATE sessions SET transcript_path=? WHERE id=?', (home + kind + path.split(kind, 1)[1], sid))
    c.commit(); order = [(s, int(re.match(r'needle(\d+)', p)[1])) for s, p in c.execute('SELECT id, first_prompt FROM sessions ORDER BY last_event_at DESC')]; c.close(); rng = random.Random(no); gone = set(); steps = []
    for step, b in enumerate((old, new, old, new, new)):
        e = Engine(b, home, env); is_old = b == old; n0 = logcount(home, DONE)
        if is_old:
            for i in range(5): bench.spawn(e, bench.LIVE[i], str(uuid.uuid4()), 'starts')
            left = [x for x in order if ('chat', x[1]) not in gone]; pick = left[:12] + rng.sample(left[12:], 18); rng.shuffle(pick)
            for s, n in pick:
                if e.get('/sessions/%s/forget' % s, {})[0] == 200: gone.add(('chat', n))
                time.sleep(.05)
            time.sleep(5)
        else: time.sleep(12)
        v = None
        if not is_old and step == 4: e.get('/sessions/%s/forget' % next(s for s, n in order if ('chat', n) not in gone), {}); time.sleep(1)
        e.stop(); x = scan(home, gone); steps.append(('old' if is_old else 'new', {f: v for f, v in x.items()} or 'clean', 'header %d' % version(state(home)), None if is_old else 'rebuilt %d' % (logcount(home, DONE) - n0)))
    s = fresh('sdigest(*a)', home); say(run=no, deleted=len(gone), steps=steps, integrity=s['integrity'], sessions=s['sessions'][0], of=len(order), due=s['due'], dirty=fresh('unused(*a)', state(home))['dirty']); shutil.rmtree(home)
