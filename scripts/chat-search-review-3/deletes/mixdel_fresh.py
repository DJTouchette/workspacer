#!/usr/bin/env python3
"""Deletes while an import AND live answers write at once; then every byte the engine keeps is searched.
  mixdel.py ENGINE HOME RUNS [kill]     HOME: bench.py init, then gen_cjk.py files HOME --chats 250 --mb 60
Each run on a copy: 6 agents stream, 250 chats come in, 20 of those and the 6 agents' chats are deleted meanwhile.
Looked for: text marks and the index's pairs of characters only the deleted chats have, and any unused byte that is not 0."""
import os, random, re, shutil, sqlite3, subprocess, sys, threading, time, uuid
import bench
from bench import Engine, db, index_state
from faults import say, found, wait_indexed, check, logged
from dlib import *

def agent_script(home):
    s = open(os.environ['AGENTS_PY']).read()
    s = s.replace('WORDS = 40', 'WORDS = 250').replace('time.sleep(0.01)', 'time.sleep(0.004)')
    own = "chr(0x27000 + os.getpid() %% 0x2000) + chr(0x29000 + os.getpid() * 31 %% 0x1500) + ' z%dz%d-%s%d ' % (os.getpid(), turn, part, n)"
    s = s.replace("'t%d-%s%d ' % (turn, part, n)", own.replace('%%', '%'))
    s = s.replace("HOME = os.environ['HOME']", "HOME = os.environ['HOME']\nopen(HOME + '/pids', 'a').write('%d\\n' % os.getpid())", 1)
    with open(home + '/agent', 'w') as f: f.write(s)
    os.chmod(home + '/agent', 0o755)

def run(engine, base, home, kill, no):
    shutil.copytree(base, home, ignore=shutil.ignore_patterns('engine.log'))
    os.makedirs(home + '/tmp')
    agent_script(home)
    c = sqlite3.connect(home + '/data/state.db'); c.execute('PRAGMA secure_delete=ON')
    for sid, path in c.execute('SELECT id, transcript_path FROM sessions').fetchall():
        kind = '/.claude/' if '/.claude/' in path else '/.codex/'
        c.execute('UPDATE sessions SET transcript_path=? WHERE id=?', (home + kind + path.split(kind, 1)[1], sid))
    c.commit()
    order = [(s, int(re.match(r'needle(\d+)', p)[1])) for s, p in c.execute('SELECT id, first_prompt FROM sessions ORDER BY last_event_at DESC')]
    c.close()
    env = {'TMPDIR': home + '/tmp', 'SQLITE_TMPDIR': home + '/tmp'}
    e = Engine(engine, home, env); stop = threading.Event(); lat = []
    agents = [str(uuid.uuid4()) for _ in range(6)]
    for i, sid in enumerate(agents): bench.spawn(e, bench.LIVE[i % 5], sid, 'streams')
    talkers = list(agents); last, zero = [0], []
    def watch():
        was = 1
        while not stop.is_set():
            now = wal()
            if now == 0 and was: zero.append(time.time())
            was = now; time.sleep(.002)
    def talk():
        while not stop.is_set():
            for sid in list(talkers):
                try:
                    if e.get('/sessions/' + sid)[1].get('mode') == 'input': e.get('/sessions/%s/message' % sid, {'text': 'more please'})
                except Exception: pass
            stop.wait(.7)
    th = threading.Thread(target=talk); wal = lambda: os.path.getsize(home + '/data/chats.db-wal') if os.path.exists(home + '/data/chats.db-wal') else 0
    th.start(); w = threading.Thread(target=watch); w.start()
    gone, sizes = set(), []
    count = lambda: db(home).execute('SELECT COUNT(*) FROM chats').fetchone()[0]
    pids = lambda: [int(x) for x in open(home + '/pids').read().split()] if os.path.exists(home + '/pids') else []
    pid_of = {}
    def forget(sid):
        t = time.time(); s = e.get('/sessions/%s/forget' % sid, {}); last[0] = time.time(); lat.append((time.time() - t) * 1000); return s
    time.sleep(1.2)
    gone_sid, t0 = [], time.time()
    dels = 0; coming = 0
    while dels < 20 and time.time() - t0 < 25:
        n = count()
        for at in (n + 1, n, max(0, n - 3)):
            if at < len(order) and order[at][0] not in gone_sid and dels < 20:
                s = forget(order[at][0])
                if s[0] == 200: gone_sid.append(order[at][0]); gone.add(('chat', order[at][1])); dels += 1
        if len(agents) - len(talkers) < min(4, dels // 7 * 2):   # two agents each time
            for sid in talkers[:2]:
                talkers.remove(sid)
                mine = {int(x) for b, in db(home).execute("SELECT body FROM items i JOIN chats c ON c.rowid=i.chat WHERE session_id=? AND body LIKE '%z%z%'", (sid,)) for x in re.findall(r'z(\d+)z\d+-', b)}
                e.get('/sessions/%s/signal' % sid, {'signal': 'SIGTERM'})
                for _ in range(100):
                    s = forget(sid)
                    if s[0] == 200: break
                    time.sleep(.05)
                if s[0] != 200: say(run=no, not_deleted=s, sid=sid); continue
                gone_sid.append(sid); gone |= {('live', p) for p in mine}
        time.sleep(.05)
    live = {live_ab(p): p for p in pids()}
    kept = {('live', int(x)) for b, in db(home).execute("SELECT body FROM items WHERE body LIKE '%z%z%-a%'") for x in re.findall(r'z(\d+)z\d+-', b)}
    gone |= {('live', p) for p in live.values()} - kept if len(talkers) == 0 else set()
    out, t1 = {}, last[0]
    look = lambda: scan(home, gone, live); quick = lambda: scan(home, gone, live, ('chats.db', 'state.db'))
    at = lambda: '%.1f s' % (time.time() - t1)
    for wait in (0, 1, 5):
        time.sleep(max(0, t1 + wait - time.time())); k = at(); out[k] = quick()
    out['everywhere ' + at()] = look(); out['chats then'] = count(); emptied = None
    while time.time() - t1 < 40:
        if not quick(): emptied = at(); break
        time.sleep(.3)
    out['first clean look'] = emptied
    stop.set(); th.join(); w.join(); out['log emptied after last delete, s'] = [round(z - t1, 2) for z in zero if z >= t1 - .5][:4]; out['emptied in all'] = len(zero)
    if kill:
        time.sleep(random.random()); e.kill(); out['killed'] = look()
        e = Engine(engine, home, env); time.sleep(3); out['next start'] = look(); 
    wait = wait_indexed(e, home, int(os.environ.get('WAIT', 90))); back = [s for s in gone_sid if db(home).execute('SELECT 1 FROM chats WHERE session_id=?', (s,)).fetchone()]
    for pid in pids():
        try: os.kill(pid, 15)
        except OSError: pass
    e.stop(); out['stopped'] = look()
    if os.environ.get('AFTER'):     # the new version has the file next, twice
        for turn in (1, 2):
            e = Engine(os.environ['AFTER'], home, env); wait_indexed(e, home, 60); time.sleep(8); e.stop(); out['new version, start %d' % turn] = look()
    nobody, size = {}, {n: os.path.getsize(home + '/data/' + n) for n in os.listdir(home + '/data') if n.endswith('-wal')}
    for name in ('chats.db', 'state.db'): nobody[name] = unused_of(home, name)
    say(run=no, deleted=len(gone_sid), marks_for=len(gone), back=back, indexed=wait, delete_ms=[round(min(lat)), round(sorted(lat)[len(lat) // 2]), round(max(lat))],
        **{k: v if v or not isinstance(v, dict) else 'clean' for k, v in out.items()}, unused={k: v if v['dirty'] or v['orphans'] else 'all 0 in %d pages' % v['pages'] for k, v in nobody.items()},
        log_after_stop=size, found_of_others=sum(len([k for k in marks(open(f, 'rb').read(), live) if k not in gone]) for f in files(home) if f.endswith('/chats.db')), sqlite={n: version(home + '/data/' + n) for n in ('chats.db', 'state.db')}, other=sorted({'/'.join(os.path.relpath(f, home).split('/')[:2]) for f in files(home)}), log=sorted(set(logged(home, 999)))[:4], fresh_integrity=__import__('subprocess').run([sys.executable, '-c', 'import sys,sqlite3;print(sqlite3.connect(sys.argv[1]).execute("PRAGMA integrity_check(3)").fetchall())', home + '/data/chats.db'], capture_output=True, text=True).stdout.strip(), **check(home))
    shutil.rmtree(home)

if __name__ == '__main__':
    engine, base, runs, *kill = sys.argv[1:]
    for no in range(int(runs)):
        run(os.path.abspath(engine), os.path.abspath(base), os.path.abspath(base) + '-mix%d-%d' % (os.getpid(), no), bool(kill), no)
