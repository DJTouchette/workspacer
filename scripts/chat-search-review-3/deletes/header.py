#!/usr/bin/env python3
"""NEW has the file, the user goes back to OLD and deletes a few chats there, then forward: does NEW notice, and what is left?
  header.py NEW HOME OLD RUNS DELETES    HOME: saved chats, last written by NEW. 3 agents write while OLD deletes."""
import uuid
from statelib import *
new, base, old, runs, k = sys.argv[1:]; tally = {}; rng = random.Random(int(k))
home = os.path.abspath(base) + '-hd%d' % os.getpid()
for no in range(int(runs)):
    env = copy(base, home); ids = [(r[0], int(re.match(r'needle(\d+)', r[1])[1])) for r in sqlite3.connect(state(home)).execute('SELECT id, first_prompt FROM sessions')]
    was = version(state(home)); e = Engine(old, home, env); ag = [str(uuid.uuid4()) for _ in range(int(os.environ.get('AGENTS', 3)))]; [bench.spawn(e, bench.LIVE[i], s, 'starts') for i, s in enumerate(ag)]; time.sleep(.5); gone = set()
    for s, n in rng.sample(ids, int(k)):
        if e.get('/sessions/%s/forget' % s, {})[0] == 200: gone.add(('chat', n))
        time.sleep(.05)
    time.sleep(1); e.stop(); then = version(state(home)); left = scan(home, gone); e = Engine(new, home, env); time.sleep(3); e.stop(); after = scan(home, gone)
    key = ('header old' if then < 3055000 or logcount(home, DONE) else 'header still new', 'rewritten' if logcount(home, DONE) else 'not rewritten', 'text left by old' if left else 'nothing left', 'STILL THERE' if after else 'clean'); tally[key] = tally.get(key, 0) + 1
    if after: say(run=no, was=was, then=then, left=after)
say(old=old.split('bin/')[1][:4], agents=os.environ.get('AGENTS', 3), deletes=k, tally={' | '.join(a): b for a, b in tally.items()}); shutil.rmtree(home)
