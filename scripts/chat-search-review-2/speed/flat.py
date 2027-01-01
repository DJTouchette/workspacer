#!/usr/bin/env python3
"""flat.py HOME: put all of Codex's rollouts into one day folder (as if all were of one day), nothing else."""
import os, sys, glob, sqlite3
h = os.path.abspath(sys.argv[1]); to = h + '/.codex/sessions/2026/12/31'; os.makedirs(to, exist_ok=True)
db = sqlite3.connect(h + '/data/state.db'); n = 0
for id, p in db.execute("SELECT id, transcript_path FROM sessions WHERE provider='codex'").fetchall():
    p = h + p[p.index('/.codex/'):]; q = to + '/' + os.path.basename(p)
    if p != q: os.rename(p, q)
    db.execute('UPDATE sessions SET transcript_path=? WHERE id=?', (q, id)); n += 1
db.commit(); os.system("find '%s/.codex/sessions' -type d -empty -delete" % h); print(n, 'moved')
