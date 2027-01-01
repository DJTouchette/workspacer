#!/usr/bin/env python3
"""The index in odd states.  odd.py BIN HOME [missing_table missing_trigger empty readonly lock_index two]"""
import os, shutil, sqlite3, subprocess, sys, time, uuid
from bench import Engine, db, index_state, sizes
from faults import say, found, wait_indexed, logged, digest, same, check, talk


def start(new, home):
    e = Engine(new, home)
    wait_indexed(e, home)
    e.stop()
    return digest(home)


def after(new, home, before, what):
    e = Engine(new, home)
    first = [found(e, 'needle%d' % n) for n in (0, 7, 50)]
    say(case=what, ready_s=round(e.ready, 2), problem=e.problem, at_once=[(f['hits'], f['ms'], f['incomplete']) for f in first], again_s=wait_indexed(e, home, 40))
    talk(e, 'claude', str(uuid.uuid4()), 'saidafter')
    say(said=found(e, 'saidafter')['hits'], kept=same(before, digest(home)), log=logged(home))
    e.stop()
    say(**check(home))


def sql(home, *statements):
    c = sqlite3.connect(home + '/data/chats.db', isolation_level=None)
    for s in statements:
        c.execute(s)
    c.close()


def missing_table(new, home):
    before = start(new, home)
    sql(home, 'DROP TABLE search_parts')
    after(new, home, before, 'search_parts is missing')


def missing_trigger(new, home):
    before = start(new, home)
    sql(home, 'DROP TRIGGER search_item_deleted')
    after(new, home, before, 'a trigger is missing')


def empty(new, home):
    before = start(new, home)
    sql(home, 'DELETE FROM search_index')
    after(new, home, before, 'the index lost its rows, the rest says it is whole')


def lock_index(new, home):
    """Somebody holds the lock for 20 s in the middle of indexing."""
    before = digest(home)
    hold = sqlite3.connect(home + '/data/chats.db', isolation_level=None, timeout=30)
    e = Engine(new, home)
    time.sleep(.15)
    hold.execute('BEGIN IMMEDIATE')
    a = index_state(home)
    time.sleep(8)
    say(case='locked in the middle', at=a, later=index_state(home), search=[(f['hits'], f['ms'], f['incomplete']) for f in [found(e, 'needle%d' % n) for n in (0, 7, 50)]], health=e.raw('/health')[1].get('x-workspacer-chats'))
    hold.execute('ROLLBACK')
    say(again_s=wait_indexed(e, home, 60), kept=same(before, digest(home)), log=logged(home))
    e.stop()


def readonly(new, home):
    """The data folder's chats.db on a read-only mount."""
    before = start(new, home)
    for state in ('with an index', 'without one'):
        if state == 'without one':
            from deletes import no_index
            no_index(home)
        sql(home, 'PRAGMA wal_checkpoint(TRUNCATE)')
        path = home + '/data/chats.db'
        subprocess.run(['mount', '--bind', path, path], check=True)
        subprocess.run(['mount', '-o', 'remount,bind,ro', path], check=True)
        try:
            e = Engine(new, home)
            f = [found(e, 'needle%d' % n) for n in (0, 7, 50)]
            sid = db(home).execute("SELECT session_id FROM chats LIMIT 1").fetchone()[0]
            say(case='read-only file ' + state, problem=e.problem, search=[(x['hits'], x['ms'], x['incomplete']) for x in f], opened=e.raw('/sessions/%s/conversation?limit=5' % sid)[0], log=logged(home, 3))
            e.stop()
        finally:
            subprocess.run(['umount', '-l', path])
    after(new, home, before, 'writable again')


def two(new, home):
    """Two engines on one folder, which both index."""
    from deletes import no_index
    before = digest(home)
    a, b = Engine(new, home), Engine(new, home)
    wait_indexed(a, home, 60)
    say(case='two engines', found=[(f['hits'], f['ms']) for f in [found(x, 'needle7') for x in (a, b)]])
    talk(a, 'claude', str(uuid.uuid4()), 'fromone')
    talk(b, 'codex', str(uuid.uuid4()), 'fromtwo')
    time.sleep(12)
    say(found={q: [found(x, q)['hits'] for x in (a, b)] for q in ('fromone', 'fromtwo')}, kept=same(before, digest(home)), log=logged(home))
    a.stop(), b.stop()
    say(**check(home))


def main():
    new, home, *cases = sys.argv[1:]
    for case in cases or ['missing_table', 'missing_trigger', 'empty', 'readonly', 'lock_index', 'two']:
        copy = '%s-odd-%s' % (os.path.abspath(home), case)
        shutil.copytree(home, copy, ignore=shutil.ignore_patterns('engine.log'))
        try:
            globals()[case](os.path.abspath(new), copy)
        finally:
            shutil.rmtree(copy)


if __name__ == '__main__':
    main()
