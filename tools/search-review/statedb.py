#!/usr/bin/env python3
"""state.db written anew once after an older engine used it.
statedb.py quick|kill|full|back NEW OLD HOME [MB 50]   on a copy of HOME
MB: how much state.db holds. Half as much again is deleted from it first without
`secure_delete`, in between the rest, so deleted words stay in pages in use. Then
OLD runs once. `full` (root) leaves no room for the copy, `kill` ends NEW at
moments of the rewrite, `back` goes to OLD and NEW again."""
import os, shutil, sqlite3, subprocess, sys, time, uuid
from bench import Engine, db, sizes, spawn
from faults import say, found, check, digest, same, logged

case, new, old, home = sys.argv[1], os.path.abspath(sys.argv[2]), os.path.abspath(sys.argv[3]), os.path.abspath(sys.argv[4])
mb = int(sys.argv[5]) if len(sys.argv) > 5 else 50
copy = home + '-state-%s-%d' % (case, os.getpid())
WORD = b'unwantedword'


def q(sql):
    r = subprocess.run(['sqlite3', '-readonly', '-cmd', '.timeout 10000', copy + '/data/state.db', sql], capture_output=True, text=True)
    return r.stdout.split() if not r.returncode else ['ERROR ' + r.stderr.strip()]


def state():
    left = sum(open(copy + '/data/' + f, 'rb').read().count(WORD) for f in os.listdir(copy + '/data') if f.startswith('state.db') and not f.endswith('-shm'))
    return dict(left=left, due=q("SELECT name FROM sqlite_master WHERE name='rebuild_due'"), events=q("SELECT COUNT(*) FROM events WHERE session_id='kept'")[0], integrity=q('PRAGMA integrity_check')[0], mb=round(sizes(copy)['state.db'] / 1e6, 1))


def fill():
    path = copy + '/data/state.db'
    c = sqlite3.connect(path)
    c.execute('PRAGMA secure_delete=OFF')
    c.execute('PRAGMA foreign_keys=OFF')
    row = c.execute('SELECT * FROM sessions LIMIT 1').fetchone()
    c.execute('INSERT INTO sessions VALUES (%s)' % ','.join('?' * len(row)), ('kept',) + row[1:])
    n = int(mb * 1e6 / 620)
    rows = ((('kept', 'keptwords ') if i % 3 else ('gone', 'unwantedword ')) for i in range(n * 3 // 2))
    now = int(time.time() * 1000)
    c.executemany("INSERT INTO events (session_id, timestamp, event_type, payload_json) VALUES (?, %d, 'UserPromptSubmit', ?)" % now, ((s, '{"prompt":"%s"}' % (w * (560 // len(w)))) for s, w in rows))
    c.execute("DELETE FROM events WHERE session_id='gone'")
    c.commit()
    c.close()
    # As a file that only ever had an older SQLite: this script's may be newer.
    with open(path, 'r+b') as f:
        f.seek(96)
        f.write((3046000).to_bytes(4, 'big'))
    e = Engine(old, copy)
    e.stop()
    say(case=case, after_old=state())


def wait(seconds=20):
    t = time.time()
    while q("SELECT name FROM sqlite_master WHERE name='rebuild_due'") and time.time() - t < seconds:
        time.sleep(.05)
    return round(time.time() - t, 2)


shutil.copytree(home, copy, ignore=shutil.ignore_patterns('engine.log'))
real = copy
try:
    fill()
    before = digest(copy)
    if case == 'full':
        disk = copy + '-disk'
        os.makedirs(disk)
        size = sum(sizes(copy).values())
        subprocess.run(['mount', '-t', 'tmpfs', '-o', 'size=%d' % (size + 8e6 + mb * 4e5), 'tmpfs', disk], check=True)
        shutil.copytree(copy + '/data', disk + '/data')
        copy = disk
    if case == 'kill':
        os.makedirs(copy + '/kept')
        shutil.copy(copy + '/data/state.db', copy + '/kept')
        log = lambda: os.path.getsize(copy + '/data/state.db-wal') if os.path.exists(copy + '/data/state.db-wal') else 0
        for n in range(8):
            for f in ('state.db', 'state.db-wal', 'state.db-shm'):
                if os.path.exists(copy + '/data/' + f):
                    os.remove(copy + '/data/' + f)
            shutil.copy(copy + '/kept/state.db', copy + '/data')
            e = Engine(new, copy)
            # The rewrite fills the log: at 1, 8, 15 ... MB of it, or in its first part.
            t = time.time()
            while time.time() - t < 12 and log() < (1 + 7 * n) * 1e6:
                pass
            e.p.kill()
            e.p.wait()
            say(killed=n, log_mb=round(log() / 1e6, 1), **state())
    e = Engine(new, copy)
    live, slow = str(uuid.uuid4()), 0
    t = time.time()
    while time.time() - t < 6:
        a = time.time()
        e.get('/history?limit=20')
        slow = max(slow, time.time() - a)
        time.sleep(.01)
    spawn(e, 'opencode', live, 'live')
    say(ready_s=round(e.ready, 2), slowest_history_ms=round(slow * 1000), rebuilt=wait(8), problem=e.problem, send=e.get('/sessions/%s/message' % live, {'text': 'hello there'})[0], log=[l[-160:] for l in logged(copy)], **state())
    if case == 'full':
        s = os.statvfs(copy)
        say(free_mb=round(s.f_bavail * s.f_frsize / 1e6, 1), log_mb=round(sizes(copy).get('state.db-wal', 0) / 1e6, 1))
    e.stop()
    if case == 'full':
        subprocess.run(['mount', '-o', 'remount,size=%d' % (size * 4), copy], check=True)
    if case == 'back':
        e = Engine(old, copy)
        sid = db(copy).execute("SELECT session_id FROM chats WHERE agent_id='' LIMIT 1").fetchone()[0]
        say(old_deletes=e.get('/sessions/%s/forget' % sid, {})[0])
        e.stop()
        before = {k: v for k, v in before.items() if k[0] != sid}
        say(after_old_again=state(), noted=q('SELECT COUNT(*) FROM older_deleted'))
    e = Engine(new, copy)
    time.sleep(2)
    say(next_start=wait(8), kept=same(before, digest(copy)), **state())
    e.stop()
    say(stopped=state(), **check(copy))
finally:
    if copy != real:
        subprocess.run(['umount', '-l', copy])
        os.rmdir(copy)
    shutil.rmtree(real)
