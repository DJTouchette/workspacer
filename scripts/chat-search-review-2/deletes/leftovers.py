#!/usr/bin/env python3
"""Text that an older version left in the files: does HEAD take it out after the update?
  leftovers.py OLD HEAD HOME RUNS    HOME: from gen_cjk.py files. OLD deletes 40 chats during the import; HEAD starts twice, deletes one more."""
import subprocess, uuid
from breaklib import *
def main():
    old, head, base, runs = sys.argv[1:]
    for no in range(int(runs)):
        home = os.path.abspath(base) + '-left%d-%d' % (os.getpid(), no); env = copy(base, home)
        c = sqlite3.connect(home + '/data/state.db'); c.execute('PRAGMA secure_delete=ON')
        for sid, path in c.execute('SELECT id, transcript_path FROM sessions').fetchall():
            kind = '/.claude/' if '/.claude/' in path else '/.codex/'; c.execute('UPDATE sessions SET transcript_path=? WHERE id=?', (home + kind + path.split(kind, 1)[1], sid))
        c.commit(); order = [(s, int(re.match(r'needle(\d+)', p)[1])) for s, p in c.execute('SELECT id, first_prompt FROM sessions ORDER BY last_event_at DESC')]; c.close()
        e = Engine(old, home, env); gone = set(); has = os.path.exists(home + '/data/chats.db') and 'pr3' in old or 'fc' in old; count = (lambda: db(home).execute('SELECT COUNT(*) FROM chats').fetchone()[0]) if has else (lambda: len(done) + 1); t = time.time(); done = set()
        if not has: [bench.spawn(e, bench.LIVE[i], str(uuid.uuid4()), 'starts') for i in range(5)]     # main saves no such chats: agents write to state.db meanwhile
        while len(done) < 60 and time.time() - t < 30:
            n = count()
            for at in (n + 1, n, max(0, n - 3)):
                if at < len(order) and at not in done and len(done) < 60:
                    done.add(at)
                    if e.get('/sessions/%s/forget' % order[at][0], {})[0] == 200: gone.add(('chat', order[at][1]))
            time.sleep(.02)
        time.sleep(20); pids = e.stop(); by_old = scan(home, gone); out = []
        for start in (1, 2):
            e = Engine(head, home, env); time.sleep(15)
            if start == 2:
                n = next(n for s, n in order if ('chat', n) not in gone); e.get('/sessions/%s/forget' % next(s for s, k in order if k == n), {}); gone.add(('chat', n)); time.sleep(2)
            e.stop(); out.append(scan(home, gone) or 'clean')
        say(run=no, deleted=len(gone), left_by_old=by_old or 'clean', after_head_starts=out); shutil.rmtree(home)
main()
