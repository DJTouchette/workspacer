"""S6, a hole: after r3 -> older -> r3 the header can still say 3.55 although the older one (3.46) deleted, and then r3 does not write state.db anew. Random small writes by SQLite 3.46 to a state.db r3 made; each file that keeps text is given to r3 twice.
   hole.py sql [trials] [first]      with SQLite 3.46 alone, the engine's statements
   hole.py engine OLD [trials]       the real older engine deletes 1-6 sessions and runs two agents      source kit/env.sh first"""
import struct, sys, states
from lib import *
mode = sys.argv[1]; home = states.copy(states.BULK, 'hole-' + mode); e = Engine(NEW, home); time.sleep(3); e.stop(); base = home + '/data/state.db'; names = states.needles(home); keep = home + '/base.db'; shutil.copy(base, keep)
by = lambda: struct.unpack('>I', open(base, 'rb').read(100)[96:])[0]
def left(ids): d = open(base, 'rb').read(); return [names[s] for s in ids if b'needle%d ' % names[s] in d]
def fresh():
    for x in ('', '-wal', '-shm'):
        if os.path.exists(base + x): os.remove(base + x)
    shutil.copy(keep, base)
res = {}
def r3(dele):
    if mode == 'sql':  # their chats go too, as with the engine: else r3 lists them again
        p = home + '/data/chats.db'; shutil.copy(p, home + '/chats.keep'); c = sqlite3.connect(p); c.execute('PRAGMA secure_delete=ON')
        for s in dele: c.execute('DELETE FROM items WHERE chat IN (SELECT rowid FROM chats WHERE session_id=?)', (s,)); c.execute('DELETE FROM chats WHERE session_id=?', (s,))
        c.commit(); c.close()
    for n in (1, 2):
        e = Engine(NEW, home); time.sleep(3); asked = bool(db(home, 'state.db').execute("SELECT 1 FROM sqlite_master WHERE name='rebuild_due'")); e.stop()
    out = left(dele)
    if mode == 'sql':
        for x in ('-wal', '-shm'):
            if os.path.exists(p + x): os.remove(p + x)
        shutil.move(home + '/chats.keep', p)
    return out
T = range(int(sys.argv[4]) if len(sys.argv) > 4 else 0, (int(sys.argv[4]) if len(sys.argv) > 4 else 0) + int(sys.argv[3 if mode == 'engine' else 2])) if mode == 'engine' else range(int(sys.argv[3]), int(sys.argv[3]) + int(sys.argv[2]))
for t in T:
    random.seed(t); fresh(); ids = random.sample(list(names), 20)
    if mode == 'sql':
        sql = ['PRAGMA secure_delete=ON;']; dele = ids[:random.randrange(1, 5)]
        for s in random.choices(ids, k=random.randrange(0, 12)): sql.append("UPDATE sessions SET last_event_at=%d, title='%s', last_turn='%s' WHERE id='%s';" % (1798800000 + t, 'T' * random.randrange(5, 80), '{"x":"%s"}' % ('y' * random.randrange(0, 300)), s))
        for s in dele: sql += ["DELETE FROM sessions WHERE id='%s';" % s, "DELETE FROM deleted_sessions WHERE session_id='%s';" % s]
        r = subprocess.run([SQ346, base], input='\n'.join(sql), text=True, capture_output=True); assert not r.stderr, r.stderr
    else:
        dele = ids[:random.randrange(1, 7)]; e = Engine(sys.argv[2], home)
        for s in dele: e.get('/sessions/%s/forget' % s, {})
        if t % 2:
            for s in ids[10:12]: e.launch('copilot', s, 'please zu%s now' % code(), resume=True)
            time.sleep(2.5)
            for s in ids[10:12]: e.end(s)
        e.stop()
    k = (by(), bool(left(dele))); res[k] = res.get(k, 0) + 1
    if k[1]: print('trial %d: 3.46 deleted %d sessions, header says %d, left in the file %s; after r3 ran twice %s' % (t, len(dele), k[0], left(dele), r3(dele)), flush=True)
print('(version in the header, text left): runs', res); kill_all(home); shutil.rmtree(home)
