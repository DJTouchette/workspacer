"""Does r3 notice every file an older SQLite deleted in? It looks at the version in the file's header, which SQLite writes only with page 1. A state.db of 3.55 in which the older one (main) adds, goes on with and deletes a few sessions.
   header.py OLD [runs] [bulk|small]      source kit/env.sh first"""
import struct, sys, states
from lib import *
old, runs, kind = sys.argv[1], int(sys.argv[2]), sys.argv[3] if len(sys.argv) > 3 else 'bulk'
def by(home, f='state.db'): return struct.unpack('>I', open('%s/data/%s' % (home, f), 'rb').read(100)[96:])[0]
missed = left_after = 0
for k in range(runs):
    random.seed(k); home = states.copy(states.BULK, 'header') if kind == 'bulk' else '%s/header' % ROOT
    if kind != 'bulk': shutil.rmtree(home, ignore_errors=True); os.makedirs(home)
    e = Engine(NEW, home); time.sleep(3); e.stop(); a = by(home)
    e = Engine(old, home); gone = []
    if kind == 'bulk':
        names = states.needles(home)
        for s in random.sample(list(names), random.randrange(1, 8)):
            if e.get('/sessions/%s/forget' % s, {})[0] == 200: gone.append('needle%d ' % names[s])
    else:
        for _ in range(6):
            id, c = str(uuid.uuid4()), code(); e.launch('copilot', id, 'please zu%s now' % c); time.sleep(1.5); e.end(id)
            if random.random() < .6 and e.get('/sessions/%s/forget' % id, {})[0] == 200: gone.append(c)
    time.sleep(1); e.stop(); b = by(home); l1 = raw_has(home, gone); due = None
    e = Engine(NEW, home); due = bool(db(home, 'state.db').execute("SELECT 1 FROM sqlite_master WHERE name='rebuild_due'")); time.sleep(4); e.stop(); l2 = raw_has(home, gone)
    missed += b >= 3055000; left_after += bool(l2)
    print('run %d: header says %d after r3, %d after %s deleted %d; left by it %s; after r3 %s' % (k, a, b, old, len(gone), l1, l2), flush=True); kill_all(home); shutil.rmtree(home)
print('not noticed %d of %d, text left %d' % (missed, runs, left_after))
