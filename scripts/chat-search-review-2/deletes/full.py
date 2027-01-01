#!/usr/bin/env python3
"""The disk fills up while the file is written anew, then there is room again.
  full.py ENGINE HOME ROOM_MB [tmp]   ROOM_MB free beside the data; `tmp`: the temp folder has the room instead, or not (root: tmpfs)"""
import uuid
from breaklib import *
def main():
    engine, base, room = sys.argv[1:4]; split = 'tmp' in sys.argv
    home = os.path.abspath(base) + '-full%d' % os.getpid(); os.makedirs(home)
    size = os.path.getsize(base + '/data/chats.db') + os.path.getsize(base + '/data/state.db')
    mount = lambda *o: subprocess.run(['mount', *o], check=True)
    mount('-t', 'tmpfs', '-o', 'size=%d' % (size + int(room) * 1_000_000), 'tmpfs', home)
    small = home + '-tmp'; os.makedirs(small, exist_ok=True)
    try:
        shutil.copytree(base + '/data', home + '/data'); rng = random.Random(2)
        shutil.copy(os.environ['AGENTS_PY'], home + '/agent'); os.chmod(home + '/agent', 0o755)
        before = digest(home); damage(home, 'search_index', 'leaf', 30, 'random', rng); n = 4; sid = sid_of(home, n)
        env = {'TMPDIR': small, 'SQLITE_TMPDIR': small} if split else {'TMPDIR': home, 'SQLITE_TMPDIR': home}
        e = Engine(engine, home, env); [e.search('needle%d' % k) for k in range(60)]; reply = e.get('/sessions/%s/forget' % sid, {}); io = []; t0 = time.time(); new = str(uuid.uuid4())
        bench.spawn(e, 'copilot', new, 'saidwhilefull')
        for i in range(10):
            time.sleep(10); free = shutil.disk_usage(home).free // 1_000_000
            if i == 5: e.get('/sessions/%s/message' % new, {'text': 'latersaid please'})
            io.append((int(open('/proc/%d/io' % e.p.pid).read().split('wchar: ')[1].split()[0]) // 1_000_000, free, round(e.cpu(), 1)))
        rows = lambda m: db(home).execute("SELECT COUNT(*) FROM items WHERE body LIKE ?", ('%' + m + '%',)).fetchone()[0]
        say(room=room, split=split, delete=reply[1], health=e.raw('/health')[1].get('x-workspacer-chats'), each_10s_wchar_mb_free_mb_cpu_s=io, saved=(rows('saidwhilefull'), rows('latersaid')), olds=olds(home), index=bench.index_state(home),
            search=[found(e, q)['hits'] for q in ('saidwhilefull', 'latersaid', 'needle7', 'needle4')], log=sorted({l[:170] for l in logged(home, 999) if 'pass exceeded' not in l and 'not given back' not in l})[:8], full_errors=open(home + '/engine.log', errors='replace').read().count('is full'), pairs_left=scan(home, {('chat', n)}))
        mount('-o', 'remount,size=%d' % (size * 5), home)
        e.get('/sessions/%s/message' % new, {'text': 'roomagain please'}); time.sleep(45)
        say(room_again=olds(home), index=bench.index_state(home), saved=(rows('saidwhilefull'), rows('latersaid'), rows('roomagain')), health=e.raw('/health')[1].get('x-workspacer-chats'), log=logged(home, 3), left=scan(home, {('chat', n)}) or 'clean')
        e.get('/sessions/%s/signal' % new, {'signal': 'SIGTERM'}); time.sleep(1); e.stop(); e = Engine(engine, home, env); done = settled(home, 60); time.sleep(3)
        say(next_start=done, olds=olds(home), left=scan(home, {('chat', n)}) or 'clean', kept=same({k: v for k, v in before.items() if k[0] != sid}, digest(home)), integrity=integrity(home), found=needles(e, [1, 7, 50, 100], {4}), health=e.raw('/health')[1].get('x-workspacer-chats'))
        e.stop()
    finally:
        subprocess.run(['umount', '-l', home]); os.rmdir(home); shutil.rmtree(small)
import subprocess
main()
