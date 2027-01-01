#!/usr/bin/env python3
"""What search does to the saved chats when things go wrong. Each works on a
copy of HOME (beside it, removed afterwards) and says what it found.

  faults.py kill BIN HOME [--times 5]    kill -9 at random moments of indexing
  faults.py back NEW OLD HOME            NEW, then OLD (which also writes), then NEW
  faults.py full BIN HOME                no room left (needs root: a tmpfs)
  faults.py locked BIN HOME              another process holds the write lock
  faults.py damaged BIN HOME             pages of the index, then of the chats, overwritten
"""
import argparse, hashlib, json, os, random, shutil, sqlite3, subprocess, sys, time, uuid
import bench
from bench import Engine, db, index_state, sizes, spawn


def digest(home):
    """Everything of every chat, whatever the index is like: {(session, agent): hash}."""
    c, out = db(home), {}
    for row, sid, agent in c.execute('SELECT rowid, session_id, agent_id FROM chats').fetchall():
        h = hashlib.sha256()
        for item in c.execute('SELECT id, seq, kind, at, body, source FROM items WHERE chat=? ORDER BY id', (row,)):
            h.update(repr(item).encode())
        out[sid, agent] = h.hexdigest()
    return out


def same(before, after):
    return dict(lost=len(before.keys() - after.keys()), changed=sum(after.get(k) not in (None, v) for k, v in before.items()), added=len(after.keys() - before.keys()))


def check(home):
    try:
        sound = db(home).execute('PRAGMA integrity_check(3)').fetchone()[0]
    except sqlite3.DatabaseError as e:
        sound = str(e)
    return dict(integrity=sound, **index_state(home))


def wait_indexed(e, home, timeout=900):
    t = time.time()
    while time.time() - t < timeout:
        if index_state(home).get('behind') == 0:
            return round(time.time() - t, 1)
        time.sleep(.2)
    return 'not within %d s: %s' % (timeout, index_state(home))


def say(**kw):
    print(json.dumps(kw, ensure_ascii=False), flush=True)


def found(e, words):
    ms, status, reply = e.search(words)
    return dict(q=words, ms=round(ms), status=status, hits=len(reply['results']) if isinstance(reply, dict) and 'results' in reply else reply,
                incomplete=reply.get('incomplete') if isinstance(reply, dict) else None)


def logged(home, n=5):
    lines = open(home + '/engine.log', errors='replace').read().splitlines()
    return [l[28:300] for l in lines if ' WARN ' in l or ' ERROR ' in l or 'panicked' in l][-n:]


def kill(a, home):
    before = digest(home)
    for n in range(a.times):
        e = Engine(a.bins[0], home)
        time.sleep(random.uniform(.1, a.within))
        e.kill()
        say(killed=n, **check(home))
    e = Engine(a.bins[0], home)
    say(problem=e.problem, rest_s=wait_indexed(e, home), search=[found(e, 'needle%d' % n) for n in (0, 7, 50)], kept=same(before, digest(home)))
    e.stop()
    say(**check(home), log=logged(home))


def talk(e, provider, sid, mark, resume=False):
    say(started=provider, reply=spawn(e, provider, sid, mark, resume)[0])
    t = time.time()
    items = lambda: len([i for i in (e.get('/sessions/%s/conversation?limit=20' % sid)[1] or {}).get('items', []) if i['kind'] == 'assistant_text'])
    while time.time() - t < 30 and (items() < 2 or e.get('/sessions/' + sid)[1].get('mode') != 'input'):
        time.sleep(.1)


def back(a, home):
    new, old = a.bins
    e = Engine(new, home)
    wait_indexed(e, home)
    forward = {p: str(uuid.uuid4()) for p in bench.LIVE}
    for p, sid in forward.items():
        talk(e, p, sid, 'newversion%s' % p)
    time.sleep(2)
    e.stop()
    first = digest(home)
    say(step='new', **check(home), sizes=sizes(home))
    e = Engine(old, home)
    say(step='old', ready_s=round(e.ready, 2), problem=e.problem)
    olds = {p: str(uuid.uuid4()) for p in bench.LIVE}
    for p, sid in olds.items():
        talk(e, p, sid, 'oldversion%s' % p)
    gone = db(home).execute("SELECT session_id FROM chats WHERE agent_id='' ORDER BY updated_at LIMIT 1 OFFSET 20").fetchone()[0]
    word = db(home).execute("SELECT body FROM items WHERE kind='user_message' AND chat=(SELECT rowid FROM chats WHERE session_id=? AND agent_id='') ORDER BY id LIMIT 1", (gone,)).fetchone()[0].split('needle')[1].split()[0]
    for p, sid in forward.items():
        talk(e, p, sid, 'addedbyold%s' % p, resume=True)
    say(deleted=gone, reply=e.get('/sessions/%s/forget' % gone, {}))
    time.sleep(6)
    e.stop()
    second = digest(home)
    say(step='after old', kept=same(first, second), **check(home), log=logged(home))
    e = Engine(new, home)
    say(step='new again', ready_s=round(e.ready, 2), problem=e.problem, at_once=[found(e, 'oldversion' + p) for p in bench.LIVE], deleted=found(e, 'needle' + word))
    say(caught_up_s=wait_indexed(e, home), found=[found(e, w + p) for p in bench.LIVE for w in ('newversion', 'oldversion', 'addedbyold')], deleted=found(e, 'needle' + word), kept=same(second, digest(home)))
    e.stop()
    say(**check(home), log=logged(home))


def full(a, home):
    room = os.path.getsize(home + '/data/chats.db') + a.room * 1_000_000
    disk = home + '-disk'
    os.makedirs(disk, exist_ok=True)
    subprocess.run(['mount', '-t', 'tmpfs', '-o', 'size=%d' % room, 'tmpfs', disk], check=True)
    try:
        shutil.copytree(home + '/data', disk + '/data')
        before = digest(disk)
        e = Engine(a.bins[0], disk)
        say(problem=e.problem, room_mb=a.room)
        talk(e, 'claude', str(uuid.uuid4()), 'saidwhilefull')
        time.sleep(15)
        say(health=e.raw('/health')[1].get('x-workspacer-chats'), state=index_state(disk), search=[found(e, 'saidwhilefull'), found(e, 'needle3')], free_mb=shutil.disk_usage(disk).free / 1e6, cpu_s=e.cpu(), log=logged(disk))
        subprocess.run(['mount', '-o', 'remount,size=%d' % (room * 3), disk], check=True)
        say(room_again_s=wait_indexed(e, disk, 120), health=e.raw('/health')[1].get('x-workspacer-chats'), search=found(e, 'saidwhilefull'), kept=same(before, digest(disk)))
        e.stop()
        say(**check(disk))
    finally:
        subprocess.run(['umount', '-l', disk])
        os.rmdir(disk)


def locked(a, home):
    if a.opened_before:
        e = Engine(a.bins[0], home)
        wait_indexed(e, home, 20)
        e.stop()
    hold = sqlite3.connect(home + '/data/chats.db', isolation_level=None, timeout=30)
    before = digest(home)
    for when in ('before start', 'while it runs'):
        if when == 'before start':
            hold.execute('BEGIN IMMEDIATE')
            e = Engine(a.bins[0], home)
        else:
            e = Engine(a.bins[0], home)
            time.sleep(1)
            hold.execute('BEGIN IMMEDIATE')
        say(when=when, ready_s=round(e.ready, 2), problem=e.problem)
        sid = str(uuid.uuid4())
        talk(e, 'claude', sid, 'saidwhilelocked')
        say(health=e.raw('/health')[1].get('x-workspacer-chats'), search=[found(e, 'saidwhilelocked'), found(e, 'needle3')], state=index_state(home))
        hold.execute('ROLLBACK')
        say(freed=wait_indexed(e, home, 45), health=e.raw('/health')[1].get('x-workspacer-chats'), search=found(e, 'saidwhilelocked'), kept=same(before, digest(home)), log=logged(home))
        e.stop()


def damaged(a, home):
    e = Engine(a.bins[0], home)
    wait_indexed(e, home)
    e.stop()
    path = home + '/data/chats.db'
    c = sqlite3.connect(path)
    c.execute('PRAGMA wal_checkpoint(TRUNCATE)')
    size = c.execute('PRAGMA page_size').fetchone()[0]
    for table in ('search_index', 'search_chats', 'items'):
        before = digest(home)
        pages = [r[0] for r in c.execute('SELECT pageno FROM dbstat WHERE name=? ORDER BY RANDOM() LIMIT 3', (table,))]
        c.close()
        keep = open(path, 'rb').read()
        with open(path, 'r+b') as f:
            for page in pages:
                f.seek((page - 1) * size)
                f.write(os.urandom(size))
        say(damaged=table, pages=pages)
        e = Engine(a.bins[0], home)
        say(ready_s=round(e.ready, 2), problem=e.problem, search=[found(e, 'needle%d' % n) for n in (0, 7, 50)])
        talk(e, 'claude', str(uuid.uuid4()), 'saidafterdamage')
        say(again_s=wait_indexed(e, home, 60), search=[found(e, 'needle%d' % n) for n in (0, 7, 50)] + [found(e, 'saidafterdamage')], log=logged(home))
        e.stop()
        if table != 'items':
            say(kept=same(before, digest(home)), **check(home))
        for name in os.listdir(home + '/data'):
            if name.startswith('chats.db'):
                os.remove(home + '/data/' + name)
        open(path, 'wb').write(keep)
        c = sqlite3.connect(path)


def main():
    p = argparse.ArgumentParser()
    p.add_argument('fault', choices=['kill', 'back', 'full', 'locked', 'damaged'])
    p.add_argument('args', nargs='+')
    p.add_argument('--times', type=int, default=5)
    p.add_argument('--within', type=float, default=5, help='seconds a run of `kill` has at most')
    p.add_argument('--opened-before', action='store_true', help='`locked`: this version had the files before')
    p.add_argument('--room', type=int, default=2, help='MB free for `full`')
    a = p.parse_args()
    *a.bins, home = a.args
    a.bins = [os.path.abspath(b) for b in a.bins]
    copy = os.path.abspath(home) + '-' + a.fault
    shutil.copytree(home, copy, ignore=shutil.ignore_patterns('engine.log'))
    try:
        globals()[a.fault](a, copy)
    finally:
        shutil.rmtree(copy)


if __name__ == "__main__":
    main()
