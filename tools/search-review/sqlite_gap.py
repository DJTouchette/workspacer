#!/usr/bin/env python3
"""Does a SQLite with secure_delete=ON leave text of deleted rows in the file?

  curl -sL https://static.crates.io/crates/libsqlite3-sys/libsqlite3-sys-0.30.1.crate | tar xz
  D=libsqlite3-sys-0.30.1/sqlite3
  gcc -O1 -I$D -o run sqlite_run.c $D/sqlite3.c -lm -ldl -lpthread
  ./sqlite_gap.py ./run

Rows grow as a streamed reply does, several chats in turn; then the chats with an
even number are deleted. Printed is how often their text is still there, for five
random orders: 0 everywhere is right. 3.46.0 to 3.54.1 leave some, 3.55.0 none.
"""
import os, random, re, subprocess, sys, tempfile


def run(binary, path, seed, longest, jump):
    r, sql, size = random.Random(seed), ['PRAGMA journal_mode=WAL;', 'PRAGMA secure_delete=ON;',
        'CREATE TABLE items(rowid INTEGER PRIMARY KEY, chat INT, id INT, body TEXT, UNIQUE(chat,id));'], {}
    for _ in range(1500):
        chat = r.randrange(10)
        if not size.get(chat) or size[chat][1] >= longest or r.random() < .1:
            size[chat] = [size.get(chat, [0, 0])[0] + 1, 0]
        size[chat][1] = min(longest, size[chat][1] + r.randrange(1, jump))
        id, n = size[chat]
        sql.append("INSERT INTO items(chat,id,body) VALUES(%d,%d,'%s') ON CONFLICT(chat,id) DO UPDATE SET body=excluded.body;" % (chat, id, ('z%dz%05d ' % (chat, id)) * (n // 9 + 1)))
    sql += ['DELETE FROM items WHERE chat=%d;' % chat for chat in range(0, 10, 2)]
    for end in ('', '-wal', '-shm'):
        if os.path.exists(path + end):
            os.remove(path + end)
    subprocess.run([binary, path], input='\n'.join(sql) + '\n', text=True, check=True)
    with open(path, 'rb') as f:
        return sum(int(chat) % 2 == 0 for chat in re.findall(rb'z(\d+)z\d\d', f.read()))


with tempfile.TemporaryDirectory() as folder:
    for longest in (300, 900):
        for jump in (40, 300, 900):
            print(longest, jump, [run(os.path.abspath(sys.argv[1]), folder + '/x.db', seed, longest, jump) for seed in range(5)])
