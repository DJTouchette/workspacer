#!/usr/bin/env python3
"""A disk without room for chats.db to be written anew (after damage to the index).
fulldisk.py BIN HOME ROOM TEMP FS [fill]
ROOM: free space, in sizes of chats.db. TEMP: where SQLite's temporary file goes,
`same` disk or `other`. FS: tmpfs or ext4 (a file mounted as one). Needs root.
`fill`: after that another program writes until nothing is free.
One line: what was with the disk full, how many of 3 starts worked then, and what
is there once there is room again."""
import json, mmap, os, random, shutil, sqlite3, subprocess, sys, time, uuid
from bench import Engine, db, sizes, spawn
from faults import found, check, digest, same, logged, wait_indexed
from deletes import chat_of, delete

binary, source, ratio, temp, fs = os.path.abspath(sys.argv[1]), sys.argv[2], float(sys.argv[3]), sys.argv[4], sys.argv[5]
disk = os.path.abspath(source) + '-fd-%d' % os.getpid()
image = disk + '.img'
fill = len(sys.argv) > 6
out = dict(engine=binary.split('/')[-2], room=ratio, temp=temp, fs=fs, fill=fill)


def sh(*args):
    subprocess.run(args, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def tables():
    r = subprocess.run(['sqlite3', '-readonly', '-cmd', '.timeout 5000', disk + '/data/chats.db', "SELECT name FROM sqlite_master WHERE name LIKE 'search%old%' OR name='search_rebuild'"], capture_output=True, text=True)
    return r.stdout.split() if not r.returncode else [r.stderr.strip()]


def free():
    s = os.statvfs(disk)
    return s.f_bavail * s.f_frsize


def room():
    return dict(free_mb=round(free() / 1e6, 1), log_mb=round(sizes(disk).get('chats.db-wal', 0) / 1e6, 1))


def saved(word):
    return db(disk).execute('SELECT COUNT(*) FROM items WHERE kind=\'user_message\' AND body LIKE ?', ('%' + word + '%',)).fetchone()[0]


def damage():
    path = disk + '/data/chats.db'
    c = sqlite3.connect(path)
    c.execute('PRAGMA wal_checkpoint(TRUNCATE)')
    size = c.execute('PRAGMA page_size').fetchone()[0]
    at = [r[0] for r in c.execute("SELECT pageno FROM dbstat WHERE name='search_index' AND pagetype='leaf'")]
    c.close()
    with open(path, 'r+b') as f:
        for page in random.sample(at, min(200, len(at))):
            f.seek((page - 1) * size)
            f.write(os.urandom(size))


def take_all():
    try:
        with open(disk + '/other', 'ab', buffering=0) as f:
            for size in (1 << 20, 4096, 512, 1):
                try:
                    while f.write(b'x' * size) == size:
                        pass
                except OSError:
                    pass
    except OSError:
        pass


def run():
    shutil.copytree(source + '/data', disk + '/data')
    if temp == 'same':
        os.makedirs(disk + '/tmp')
        os.environ['SQLITE_TMPDIR'] = disk + '/tmp'
    e = Engine(binary, disk)
    wait_indexed(e, disk, 60)
    live = str(uuid.uuid4())
    e.stop()
    sid, other = chat_of(disk, 50)[0], chat_of(disk, 5)[0]
    before = {k: v for k, v in digest(disk).items() if k[0] not in (sid, other)}
    damage()
    e = Engine(binary, disk)
    spawn(e, 'opencode', live, 'live')
    time.sleep(1)
    out['too_early'] = bool(tables())
    with open(disk + '/ballast', 'wb') as f:
        os.posix_fallocate(f.fileno(), 0, int(free() - ratio * sizes(disk)['chats.db']))
    delete(e, sid)
    t, n = time.time(), 0
    while out['engine'] != 'persist' and not tables() and time.time() - t < 20:
        e.search('needle%d' % (n % 90))
        n += 1
    out['noticed'] = bool(tables())
    lines = lambda: open(disk + '/engine.log', errors='replace').read()
    t = time.time()
    while time.time() - t < (3 if out['engine'] == 'persist' else 30) and 'disk is full' not in lines() and 'wrote the saved chats anew' not in lines():
        time.sleep(.05)
    out['rewrite'] = 'done' if 'wrote the saved chats anew' in lines() else 'disk full' if 'disk is full' in lines() else 'neither'
    time.sleep(1)
    out['then'] = room()
    if fill:
        take_all()
    out['send'] = e.get('/sessions/%s/message' % live, {'text': 'saidwhilefull'})[0]
    time.sleep(5)
    out['message'] = dict(saved=saved('saidwhilefull'), found=found(e, 'saidwhilefull')['hits'], old_chat=found(e, 'needle7')['hits'])
    reply = delete(e, other)
    out['delete'] = reply['status']
    out['app_says'] = e.raw('/health')[1].get('x-workspacer-chats')
    time.sleep(3)
    out['before_stop'] = room()
    e.stop()
    if fill:
        take_all()
    starts = []
    for _ in range(3):
        try:
            e = Engine(binary, disk)
            time.sleep(4)
            starts.append('ok' if e.p.poll() is None and found(e, 'needle7')['hits'] == 1 else 'ended')
            e.stop()
        except SystemExit as why:
            starts.append(str(why).strip().replace('\n', ' ')[-60:])
    out['starts_while_full'], out['after_them'] = starts, room()
    os.remove(disk + '/ballast')
    if os.path.exists(disk + '/other'):
        os.remove(disk + '/other')
    e = Engine(binary, disk)
    time.sleep(9)
    after = digest(disk)
    out['with_room'] = dict(problem=e.problem, tables=tables(), message=saved('saidwhilefull'), **{k: v for k, v in same(before, after).items() if k != 'added'})
    e.stop()
    out['integrity'] = check(disk)['integrity'][:80]


os.makedirs(disk)
try:
    if fs == 'tmpfs':
        sh('mount', '-t', 'tmpfs', '-o', 'size=300m', 'tmpfs', disk)
    else:
        sh('truncate', '-s', '300M', image)
        sh('mkfs.ext4', '-q', '-m', '0', image)
        sh('mount', '-o', 'loop', image, disk)
    run()
finally:
    print(json.dumps(out), flush=True)
    subprocess.run(['umount', '-l', disk])
    os.rmdir(disk)
    if os.path.exists(image):
        os.remove(image)
