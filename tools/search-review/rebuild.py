#!/usr/bin/env python3
"""The index damaged for good: a new one is made, then chats.db is written anew.
rebuild.py time|kill|full BIN HOME     on a copy of HOME
`time` uses the app meanwhile, `kill` ends the engine at moments of the rewrite,
`full` has no room for the copy of the file."""
import mmap, os, random, shutil, sqlite3, subprocess, sys, threading, time, uuid
from bench import Engine, db, sizes, spread, spawn, index_state
from faults import say, found, check, digest, same, logged, talk, wait_indexed
from deletes import chat_of, delete, left, not_others

case, binary, home = sys.argv[1], os.path.abspath(sys.argv[2]), os.path.abspath(sys.argv[3])
copy = home + '-rebuild-' + case
disk = copy + '-disk'


second = []


def tables(home):
    # By another process: an old connection in this one, from before the engine
    # made its files again, would make a new one see a malformed file.
    r = subprocess.run(['sqlite3', '-readonly', '-cmd', '.timeout 10000', home + '/data/chats.db', "SELECT name FROM sqlite_master WHERE name LIKE 'search%old%' OR name='search_rebuild' ORDER BY 1"], capture_output=True, text=True)
    return r.stdout.split() if not r.returncode else ['ERROR ' + r.stderr.strip()]


def damage(home, rows, pages=200):
    path = home + '/data/chats.db'
    c = sqlite3.connect(path)
    c.execute('PRAGMA wal_checkpoint(TRUNCATE)')
    size = c.execute('PRAGMA page_size').fetchone()[0]
    at = [r[0] for r in c.execute("SELECT pageno FROM dbstat WHERE name='search_index' AND pagetype='leaf' LIMIT 100000")]
    c.close()
    with open(path, 'rb') as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as m:
        own = {m.find(row) // size + 1 for row in rows} & set(at)
    with open(path, 'r+b') as f:
        for page in {*random.sample(at, pages), *list(own)[:len(own) // 2 + 1]}:
            f.seek((page - 1) * size)
            f.write(os.urandom(size))


def prepare(home):
    e = Engine(binary, home)
    say(indexed_s=wait_indexed(e, home, 100))
    e.stop()
    sid, chats, marks = chat_of(home, 50)
    second[:] = chat_of(home, 5)
    before = digest(home)
    damage(home, [m for m, k in marks.items() if k == 'index row'])
    e = Engine(binary, home)
    said = delete(e, sid)
    t, n = time.time(), 0
    while not tables(home) and time.time() - t < 20:
        e.search('needle%d' % (n % 90))  # until one meets the damage
        n += 1
    say(delete=said, searches_until_noticed=n, tables=tables(home))
    return e, sid, {m: k for m, k in marks.items() if k == 'mark' or k == 'index row'}, {k: v for k, v in before.items() if k[0] != sid}


def use(e, home, lat, stop, sid):
    last = db(home).execute("SELECT session_id FROM chats WHERE agent_id='' ORDER BY updated_at DESC LIMIT 1").fetchone()[0]
    def each(name, path, body=None):
        while not stop.is_set():
            t = time.time()
            e.raw(path, body)
            lat.setdefault(name, []).append((round(t, 2), (time.time() - t) * 1000))
            time.sleep(.1)
    for name, path, body in (('health', '/health', None), ('open', '/sessions/%s/conversation?limit=200' % last, None), ('search', '/search?q=session', None), ('send', '/sessions/%s/message' % sid, {'text': 'still there?'})):
        threading.Thread(target=each, args=(name, path, body), daemon=True).start()


def timed(home):
    e, gone, marks, before = prepare(home)
    sid = str(uuid.uuid4())
    spawn(e, 'opencode', sid, 'live')
    lat, stop, t0, peak, start, mem = {}, threading.Event(), time.time(), 0, None, 0
    use(e, home, lat, stop, sid)
    deleted = None
    while time.time() - t0 < 160:
        peak = max(peak, sum(sizes(home).values()))
        mem = max(mem, e.mem()['Anonymous'])
        now = tables(home)
        if 'search_rebuild' in now and not start:
            start = time.time()
            other = db(home).execute("SELECT session_id FROM chats WHERE agent_id='' ORDER BY updated_at LIMIT 1 OFFSET 40").fetchone()[0]
            deleted = delete(e, other)
        if start and not now:
            break
        time.sleep(.05)
    end = time.time()
    time.sleep(3)
    stop.set()
    say(until_rewrite_s=start and round(start - t0, 1), rewrite_s=start and round(end - start, 1), delete_meanwhile=deleted, peak_disk_mb=round(peak / 1e6), peak_anon_mb=mem, sizes=sizes(home), tables=tables(home))
    for name, all in lat.items():
        say(what=name, before=spread([ms for t, ms in all if not start or t < start]), during=spread([ms for t, ms in all if start and start <= t <= end]))
    say(LEFT=left(home, not_others(home, marks)), log=logged(home), kept={k: v for k, v in same(before, digest(home)).items() if k != 'added'})
    e.stop()
    say(**check(home))


def kill(home):
    e, gone, marks, before = prepare(home)
    for n in range(8):
        t = time.time()
        while time.time() - t < 60 and 'search_rebuild' not in tables(home):
            if n and not tables(home):
                break
            time.sleep(.001)
        seen = tables(home)
        time.sleep(random.uniform(0, float(os.environ.get('WITHIN', .5))))
        e.kill()
        say(killed=n, seen=seen, after=tables(home), kept=same(before, digest(home)), integrity=check(home)['integrity'][:80])
        e = Engine(binary, home)
        if not seen:
            break
    say(problem=e.problem, indexed_s=wait_indexed(e, home, 60))
    time.sleep(5)
    say(tables=tables(home), LEFT=left(home, not_others(home, marks)), search=[found(e, 'needle%d' % n) for n in (7, 50)], kept=same(before, digest(home)), log=logged(home))
    e.stop()
    say(**check(home), sizes=sizes(home))


def room(home):
    s = os.statvfs(home + '/data')
    return dict(free_mb=round(s.f_bavail * s.f_frsize / 1e6, 1), sizes={k: round(v / 1e6, 1) for k, v in sizes(home).items()})


def start(home):
    try:
        return Engine(binary, home)
    except SystemExit as e:
        say(DOES_NOT_START=str(e)[:400], **room(home))


def full(home):
    """ROOM (0.8) times chats.db is free: less than a second copy of it needs."""
    size = sum(sizes(home).values())
    subprocess.run(['mount', '-t', 'tmpfs', '-o', 'size=%d' % (size * (1 + float(os.environ.get('ROOM', .8)))), 'tmpfs', disk], check=True)
    try:
        shutil.copytree(home + '/data', disk + '/data')
        say(at_first=room(disk))
        e, gone, marks, before = prepare(disk)
        say(damaged=room(disk))
        t = time.time()
        while time.time() - t < 15 and not any('full' in l for l in logged(disk)):
            time.sleep(.1)
        time.sleep(3)
        say(when='no room for the copy', after_s=round(time.time() - t), tables=tables(disk), health=e.raw('/health')[1].get('x-workspacer-chats'), log=logged(disk), **room(disk))
        try:
            talk(e, 'claude', str(uuid.uuid4()), 'saidwhilefull')
        except OSError as err:
            say(no_new_agent=str(err)[:60])
        sid, chats, more = second
        more = {m: k for m, k in more.items() if k == 'mark'}
        say(another_delete=delete(e, sid))
        time.sleep(4)
        say(LEFT_of_it=left(disk, more), search=[found(e, w) for w in ('saidwhilefull', 'needle7')], health=e.raw('/health')[1].get('x-workspacer-chats'), **room(disk))
        e.stop()
        say(stopped=room(disk))
        for n in range(3):
            e = start(disk)
            if e:
                time.sleep(4)
                say(started=n, tables=tables(disk), log=logged(disk, 2), **room(disk))
                e.stop()
        subprocess.run(['mount', '-o', 'remount,size=%d' % (size * 5), disk], check=True)
        e = start(disk)
        time.sleep(8)
        say(when='room again', problem=e.problem, tables=tables(disk), another_delete=delete(e, sid), search=found(e, 'needle7'), LEFT=left(disk, not_others(disk, marks)), kept=same({k: v for k, v in before.items() if k[0] != sid}, digest(disk)), **room(disk))
        e.stop()
        say(**check(disk))
    except sqlite3.DatabaseError:
        if 'KEEP' in os.environ:
            shutil.copytree(disk, os.environ['KEEP'])
        raise
    finally:
        subprocess.run(['umount', '-l', disk])
        os.rmdir(disk)


shutil.copytree(home, copy, ignore=shutil.ignore_patterns('engine.log'))
try:
    if case == 'full':
        os.makedirs(disk)
    {'time': timed, 'kill': kill, 'full': full}[case](copy)
finally:
    shutil.rmtree(copy)
