"""Shared by rewrite.py and friends: damage pages of chats.db, wait for the rewrite, and check that all is as before."""
import os, random, re, shutil, sqlite3, sys, time, threading, json
import bench
from bench import Engine, db
from faults import say, found, digest, same, logged
from dlib import *

def pages(home, name, kind=None, n=1, rng=random):
    c = sqlite3.connect(home + '/data/chats.db')
    size = c.execute('PRAGMA page_size').fetchone()[0]
    if name == 'ptrmap':
        total = c.execute('PRAGMA page_count').fetchone()[0]; got = list(range(2, total + 1, size // 5 + 1))
    elif name == 'freelist':
        t = struct.unpack('>I', open(home + '/data/chats.db', 'rb').read(36)[32:36])[0]; got = [t] if t else []
    else:
        got = [r[0] for r in c.execute('SELECT pageno FROM dbstat WHERE name=?' + (' AND pagetype=?' if kind else ''), (name, kind) if kind else (name,))]
    c.close()
    return size, rng.sample(got, min(n, len(got)))

def damage(home, name, kind=None, n=1, how='random', rng=random):
    if name == 'page': size, got = 4096, [int(kind)]     # page:NUMBER
    else: size, got = pages(home, name, kind, n, rng)
    with open(home + '/data/chats.db', 'r+b') as f:
        for p in got:
            f.seek((p - 1) * size)
            f.write(b'\0' * size if how == 'zero' else rng.randbytes(size))
    return got

def olds(home):
    c = db(home)
    try: return [r[0] for r in c.execute("SELECT name FROM sqlite_master WHERE type='table' AND (name LIKE 'search%old%' OR name='search_rebuild')")]
    finally: c.close()

def settled(home, timeout=90):
    """Until all chats are indexed and nothing old is left."""
    t = time.time(); why = None
    while time.time() - t < timeout:
        try:
            s = bench.index_state(home); why = (s, olds(home))
            if s.get('behind') == 0 and not why[1]: return round(time.time() - t, 1)
        except sqlite3.DatabaseError as e: why = str(e)
        time.sleep(.25)
    return 'not in %d s: %s' % (timeout, why)

def integrity(home):
    c = sqlite3.connect('file:%s/data/chats.db?mode=ro' % home, uri=True, timeout=30)
    try: return [r[0] for r in c.execute('PRAGMA integrity_check(5)')]
    except sqlite3.DatabaseError as e: return str(e)
    finally: c.close()

def refs(home):
    c = db(home)
    try: return dict(items_of_nobody=c.execute('SELECT COUNT(*) FROM items WHERE chat NOT IN (SELECT rowid FROM chats)').fetchone()[0],
                index_of_nobody=sum(c.execute('SELECT COUNT(*) FROM %s WHERE chat NOT IN (SELECT rowid FROM chats)' % t).fetchone()[0] for t in ('search_index', 'search_parts', 'search_chats')),
                auto_vacuum=c.execute('PRAGMA auto_vacuum').fetchone()[0])
    except sqlite3.DatabaseError as e: return str(e)
    finally: c.close()

def needles(e, ns, gone=()):
    """Chats not found by their own word, and deleted ones that are."""
    miss = [n for n in ns if n not in gone and not (isinstance((r := e.search('needle%d' % n)[2]), dict) and any(('needle%d ' % n) in h['snippet'] + ' ' for h in r.get('results', [])))]
    ghosts = [n for n in gone if (e.search('needle%d' % n)[2] or {}).get('results')]
    return dict(missed=miss, ghosts=ghosts)

def sid_of(home, n):
    c = db(home)
    return c.execute("SELECT session_id FROM chats c JOIN items i ON i.chat=c.rowid WHERE c.agent_id='' AND i.id=1 AND i.body LIKE ?", ('{"text":"needle%d %%' % n,)).fetchone()[0]

def copy(base, home):
    shutil.rmtree(home, ignore_errors=True); shutil.copytree(base, home, ignore=shutil.ignore_patterns('engine.log')); os.makedirs(home + '/tmp', exist_ok=True)
    return {'TMPDIR': home + '/tmp', 'SQLITE_TMPDIR': home + '/tmp'}
