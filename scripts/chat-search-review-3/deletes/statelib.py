"""state.db for the scripts here: fill it, plant text an old SQLite could have left, and check it.  Not run by itself."""
import hashlib, subprocess
from breaklib import *
PLANT = [9000 + i for i in range(40)]
def state(home): return home + '/data/state.db'
def fill(home, mb):
    """mb MB of hooks (recent, so nobody trims them) for the sessions there are"""
    c = sqlite3.connect(state(home)); c.execute('PRAGMA secure_delete=ON'); rng = random.Random(4); now = int(time.time())
    ids = [r[0] for r in c.execute('SELECT id FROM sessions')]; cols = [r[1] for r in c.execute('PRAGMA table_info(events)')]
    c.execute('UPDATE sessions SET last_event_at=?, ended_at=?', (now, now))
    for i in range(mb * 1000):
        row = dict(session_id=rng.choice(ids), event_type='PreToolUse' if i % 9 else 'UserPromptSubmit', timestamp=now - 100000 + i, payload_json=json.dumps({'hook_event_name': 'x', 'prompt': 'p%d ' % i + rng.randbytes(440).hex()}))
        c.execute('INSERT INTO events (%s) VALUES (%s)' % (','.join(row), ','.join('?' * len(row))), list(row.values()))
    c.commit(); c.execute('PRAGMA wal_checkpoint(TRUNCATE)'); c.close()
def plant(home, version=3046000, pages=40):
    """Words of a deleted chat in the unused middle of pages in use, and the header an older SQLite writes."""
    path = state(home); c = sqlite3.connect(path); c.execute('PRAGMA wal_checkpoint(TRUNCATE)')
    got = [r[0] for r in c.execute("SELECT pageno FROM dbstat WHERE pagetype='leaf' AND pageno>1 AND unused>300 ORDER BY pageno")]; c.close()
    got = random.Random(1).sample(got, min(pages, len(got))); n = 0
    with open(path, 'r+b') as f:
        for p in got:
            f.seek((p - 1) * 4096); b = f.read(4096); cells = struct.unpack('>H', b[3:5])[0]; top = struct.unpack('>H', b[5:7])[0] or 65536; lo = 8 + 2 * cells
            if b[0] in (13, 10) and top - lo > 150: f.seek((p - 1) * 4096 + lo + 60); f.write(b'plantedword deleted text '); n += 1
        if version: f.seek(96); f.write(struct.pack('>I', version))
    assert n; return n
def planted(home):
    return {os.path.basename(p): n for p in files(home) if (n := open(p, 'rb').read().count(b'plantedword'))}
def sdigest(home):
    """Sessions and hooks, as they must stay."""
    c = sqlite3.connect('file:%s?mode=ro' % state(home), uri=True, timeout=30); out = {}
    for name, sql in (('sessions', 'SELECT id, first_prompt, title, cwd, transcript_path, created_at FROM sessions ORDER BY id'), ('events', 'SELECT id, session_id, event_type, timestamp, payload_json FROM events ORDER BY id')):
        h = hashlib.sha256(); n = 0
        for r in c.execute(sql): h.update(repr(r).encode()); n += 1
        out[name] = (n, h.hexdigest()[:12])
    out['integrity'] = c.execute('PRAGMA integrity_check(3)').fetchone()[0]; out['due'] = bool(c.execute("SELECT 1 FROM sqlite_master WHERE name='rebuild_due'").fetchone()); c.close()
    return out
def fresh(expr, *args):
    return eval(subprocess.run([sys.executable, '-c', 'import sys;from statelib import *;a=eval(sys.argv[1]);print(repr(%s))' % expr, repr(args)], capture_output=True, text=True, check=True).stdout)
def temp(e):
    """Bytes of the engine's nameless temp file"""
    t = 0
    for fd in os.listdir('/proc/%d/fd' % e.p.pid):
        p = '/proc/%d/fd/%s' % (e.p.pid, fd)
        try: t = max(t, os.stat(p).st_size if '(deleted)' in os.readlink(p) else 0)
        except OSError: pass
    return t
def logcount(home, what): return open(home + '/engine.log', errors='replace').read().count(what) if os.path.exists(home + '/engine.log') else 0
DONE = 'rebuilt the db file'
size = lambda p: os.path.getsize(p) if os.path.exists(p) else 0
def same_rows(a, b): return a['sessions'] == b['sessions'] and a['events'] == b['events'] and b['integrity'] == 'ok'
