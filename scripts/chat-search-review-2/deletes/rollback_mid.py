#!/usr/bin/env python3
"""An index that is damaged, the engine killed while it makes a new one, then an older version is used (and deletes), then head again.
  rollback_mid.py HEAD OLD HOME"""
import uuid
from breaklib import *
def main():
    head, old, base = sys.argv[1:]
    for when in ('indexing', 'temp file', 'rebuild noted'):
        home = os.path.abspath(base) + '-rb%d' % os.getpid(); env = copy(base, home); before = digest(home)
        damage(home, 'search_index', 'leaf', 30, 'random', random.Random(3)); e = Engine(head, home, env)
        for n in range(60): e.search('needle%d' % n)
        t = time.time()
        while time.time() - t < 40:
            if when == 'indexing' and olds(home): time.sleep(.3); break
            big = False
            for fd in os.listdir('/proc/%d/fd' % e.p.pid):
                p = '/proc/%d/fd/%s' % (e.p.pid, fd)
                try: big |= '(deleted)' in os.readlink(p) and os.stat(p).st_size > 2e7
                except OSError: pass
            if when != 'indexing' and big: time.sleep(.0 if when == 'temp file' else .15); break
            time.sleep(.001)
        e.kill(); mid = (olds(home), integrity(home)); sids = {n: sid_of(home, n) for n in (2, 3, 60)}
        e = Engine(old, home, env); said = e.problem; gone = {}
        for n, s in sids.items(): gone[n] = e.get('/sessions/%s/forget' % s, {})
        new = str(uuid.uuid4()); bench.spawn(e, 'copilot', new, 'saidinold'); time.sleep(6); e.get('/sessions/%s/signal' % new, {'signal': 'SIGTERM'}); time.sleep(8); tables = olds(home); f = [found(e, 'needle50')['hits'], found(e, 'needle100')['hits']] if 'fc' in old else None
        e.stop(); mid2 = integrity(home); left2 = scan(home, {('chat', n) for n in sids})
        e = Engine(head, home, env); done = settled(home, 60); time.sleep(3); left = scan(home, {('chat', n) for n in sids}); ns = [n for n in range(0, 250, 5)]
        r = needles(e, ns, set(sids)); s = found(e, 'saidinold')['hits']; e.stop(); z = unused(home + '/data/chats.db')
        after = digest(home); gs = set(sids.values())
        say(killed_in=when, then=mid, old_says=said, deletes=[(g[0], g[1].get('chat_left') if isinstance(g[1], dict) else g[1]) for g in gone.values()], old_leaves=tables, old_finds=f, after_old=(mid2, left2 or 'clean'), head_again=done, left=left or 'clean', **r, saidinold=s,
            kept=same({k: v for k, v in before.items() if k[0] not in gs}, {k: v for k, v in after.items()}), integrity=integrity(home), refs=refs(home), unused=z if z['dirty'] or z['orphans'] else 'all 0')
        shutil.rmtree(home)
main()
