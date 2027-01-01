#!/usr/bin/env python3
"""state.db's rewrite in odd places.   statemore.py ENGINE HOME CASE ...
big: more than 100 MB in use: left alone? asked at each start? then made small   old:ENGINE: an older engine uses a file with the note, deletes, then ENGINE
full:MB[:both]: a disk with MB free (tmpfs)   term: SIGTERM in the rewrite, 8 times   two: a second engine on the folder"""
import uuid
from statelib import *
def run(engine, home, env, secs=7):
    n = logcount(home, DONE); w = logcount(home, 'rebuilding the db file failed'); e = Engine(engine, home, env); time.sleep(secs); d = dict(rebuilt=logcount(home, DONE) - n, failed=logcount(home, 'rebuilding the db file failed') - w, written_mb=e.written() // 10**6, planted=planted(home), due=fresh('sdigest(*a)', home)['due']); d['stop_s'] = round(e.stop(), 1); return d
def main():
    engine, base, *cases = sys.argv[1:]
    for case in cases:
        home = os.path.abspath(base) + '-sm%d' % os.getpid(); env = copy(base, home); what, *arg = case.split(':'); out = {}
        if what == 'big':
            fill(home, 75); fresh('plant(*a)', home); a = fresh('sdigest(*a)', home); out['mb'] = size(state(home)) // 10**6; out['starts'] = [run(engine, home, env) for _ in range(3)]
            b = fresh('sdigest(*a)', home); out['same'] = same_rows(a, b); out['warned'] = [l for l in logged(home, 99) if 'pass exc' not in l][:3]
            c = sqlite3.connect(state(home)); c.execute('PRAGMA secure_delete=ON'); c.execute('DELETE FROM events WHERE id % 2 = 0'); c.commit(); c.execute('PRAGMA wal_checkpoint(TRUNCATE)'); c.close(); out['half deleted'] = [run(engine, home, env) for _ in range(2)]
        if what == 'shrinks':       # too big at first; then the hooks of most sessions go, as they do a day after
            fill(home, 75); fresh('plant(*a)', home); out['first'] = run(engine, home, env); c = sqlite3.connect(state(home)); c.execute('PRAGMA secure_delete=ON'); c.execute('DELETE FROM events WHERE id > 70000'); c.commit(); c.execute('PRAGMA wal_checkpoint(TRUNCATE)'); c.close(); out['then'] = [run(engine, home, env) for _ in range(2)]
        if what == 'old':
            old = arg[0]; fresh('plant(*a)', home); a = fresh('sdigest(*a)', home)
            p = subprocess.Popen([engine, 'serve', '--hook-port', '0', '--api-port', '0', '--db-path', state(home)], env={**os.environ, 'HOME': home, **env}, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            while not fresh('sdigest(*a)', home)['due'] and p.poll() is None: time.sleep(.01)
            p.kill(); p.wait(); out['note there'] = fresh('sdigest(*a)', home)['due']
            e = Engine(old, home, env); out['old starts'] = e.raw('/health')[0]; ids = [r[0] for r in db(home).execute("SELECT session_id FROM chats WHERE agent_id='' LIMIT 6")]; out['old deletes'] = [e.get('/sessions/%s/forget' % s, {})[0] for s in ids]
            bench.spawn(e, 'copilot', str(uuid.uuid4()), 'saidinold'); time.sleep(6); out['old log'] = [l[:120] for l in logged(home, 99) if 'pass exc' not in l][:3]; e.stop(); out['then'] = fresh('sdigest(*a)', home); out['planted then'] = planted(home); out['new'] = [run(engine, home, env) for _ in range(2)]
            z = fresh('unused(*a)', state(home)); out['dirty'] = z['dirty']
        if what == 'term':
            for k in range(8):
                fresh('plant(*a)', home); a = fresh('sdigest(*a)', home); e = Engine(engine, home, env); t = time.time(); go = random.random(); full = size(state(home))
                while time.time() - t < 10 and not (temp(e) > go * full * .9 and temp(e) > 1e6): time.sleep(.0005)
                s = e.stop(); b = fresh('sdigest(*a)', home); out.setdefault('stops', []).append((round(go, 2), round(s, 1), 'same' if same_rows(a, b) else (a, b), b['due'], sum(planted(home).values())))
            out['then'] = run(engine, home, env); out['again'] = run(engine, home, env)
        if what == 'two':
            fresh('plant(*a)', home); a = fresh('sdigest(*a)', home); x, y = Engine(engine, home, env), Engine(engine, home, env); time.sleep(10); out = dict(rebuilt=logcount(home, DONE), failed=logcount(home, 'rebuilding the db file failed'), planted=planted(home)); x.stop(); y.stop(); b = fresh('sdigest(*a)', home); out['same'] = same_rows(a, b); out['due'] = b['due']; out['log'] = [l[:140] for l in logged(home, 99) if 'pass exc' not in l][:4]
        if what == 'full':
            disk = home + '-disk'; os.makedirs(disk); both = 'both' in arg; fresh('plant(*a)', home)
            if both: fresh('damage(*a, rng=random.Random(2))', home, 'search_index', 'leaf', 30, 'random')
            a = fresh('sdigest(*a)', home); chats = fresh('digest(*a)', home); total = size(state(home)) + size(home + '/data/chats.db'); subprocess.run(['mount', '-t', 'tmpfs', '-o', 'size=%d' % (total + int(arg[0]) * 10**6), 'tmpfs', disk], check=True)
            try:
                shutil.copytree(home + '/data', disk + '/data'); shutil.copy(os.environ['AGENTS_PY'], disk + '/agent'); os.chmod(disk + '/agent', 0o755); env = {'TMPDIR': disk, 'SQLITE_TMPDIR': disk}
                e = Engine(engine, disk, env); wr = lambda: int(open('/proc/%d/io' % e.p.pid).read().split('wchar: ')[1].split()[0]) // 10**6
                if both: [e.search('needle%d' % n) for n in range(40)]
                time.sleep(6); i = [wr()]; s = str(uuid.uuid4()); r = bench.spawn(e, 'copilot', s, 'saidwhilefull'); time.sleep(8); i.append(wr()); gone = e.get('/sessions/%s/forget' % fresh('sid_of(*a)', disk, 9), {})
                out.update(wchar_mb=i, spawn=r[0], saved=db(disk).execute("SELECT COUNT(*) FROM items WHERE body LIKE '%saidwhilefull%'").fetchone()[0], delete=(gone[0], str(gone[1])[:120]), due=fresh('sdigest(*a)', disk)['due'], rebuilt=logcount(disk, DONE), failed=logcount(disk, 'rebuilding the db file failed'), log=sorted({l[:150] for l in logged(disk, 99) if 'pass exc' not in l})[:5], free_mb=shutil.disk_usage(disk).free // 10**6)
                e.get('/sessions/%s/signal' % s, {'signal': 'SIGTERM'}); time.sleep(.5); e.stop(); subprocess.run(['mount', '-o', 'remount,size=%d' % (total * 6), disk], check=True); out['with room'] = run(engine, disk, env, 12); out['once more'] = run(engine, disk, env, 5)
                b = fresh('sdigest(*a)', disk); out['sessions'] = (a['sessions'][0], b['sessions'][0]); out['integrity'] = (b['integrity'], fresh('integrity(*a)', disk)); out['chats'] = fresh('same(a[1], digest(a[0]))', disk, chats); out['olds'] = fresh('olds(*a)', disk)
            finally: subprocess.run(['umount', '-l', disk]); os.rmdir(disk)
        say(case=case, **out); shutil.rmtree(home, ignore_errors=True)
main()
