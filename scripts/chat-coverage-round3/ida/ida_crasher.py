#!/usr/bin/env python3
"""A transcript that really ends the engine: 700,000 rows, whose index needs
more memory than there is (prlimit --as). Left out after the second time? Do the others get
imported, does asking again work, and what comes of it when the session is
resumed and ends again?   ida_crasher.py"""
from ida_lib import *


MORE = int((sys.argv[1:] or [25])[0])


def limit(rig, more):
    size = int(next(l for l in open('/proc/%d/status' % rig.serve.pid) if l.startswith('VmSize')).split()[1]) << 10
    subprocess.run(['prlimit', '--pid', str(rig.serve.pid), '--as=%s:unlimited' % (size + (more << 20) if more else 'unlimited')], check=True)


def up_for(rig, seconds):
    """False if the engine ended meanwhile."""
    end = time.time() + seconds
    while time.time() < end:
        if rig.serve.poll() is not None: rig.ws = None; return False
        time.sleep(0.5)
        if time.time() > end - seconds + 13 and not (tried(rig.importing) or {}).get('running'): break
    return rig.serve.poll() is None


def main():
    class Lean(IdaRig):
        def env(self): return dict(super().env(), MALLOC_ARENA_MAX='1')
    rig = Lean('ida-crasher')
    try:
        rig.start(); id = rig.launch('claude', 'SAY bad-old'); rig.has(id, 'bad-old'); rig.settled(id); rig.end(id); time.sleep(1); rig.stop()
        rows = [json.loads(l) for l in open(rig.file_of(id))]; tip = [r for r in rows if r.get('uuid')][-1]['uuid']
        with open(rig.file_of(id), 'a') as f:
            for n in range(700000): f.write('{"type":"system","uuid":"%08d-0000-4000-8000-000000000000","parentUuid":"%s"}\n' % (n, tip))
        good = []
        for n in range(5):
            t = Tree('g%d' % n); t.reply(t.user(None)); g = str(uuid.uuid4()); open(rig.file_of(g), 'w').write(t.lines()); rig.add(g, path=rig.file_of(g), age=100 + n if n else -100); good.append(g)
        [os.remove(p) for p in glob.glob(rig.root + '/data/chats.db*')]
        def rounds(what, run, n=6):
            crashes = 0
            for _ in range(n):
                if rig.serve.poll() is not None: rig.start(); time.sleep(7); limit(rig, MORE)
                tried(run)
                if up_for(rig, 90): break
                crashes += 1
            print('   %s: the engine ended %d times; %s; reading %s' % (what, crashes, open(rig.root + '/serve.log').read()[-90:].strip(), rig.one('select * from reading'))); return crashes
        rig.start(); time.sleep(7); limit(rig, MORE); c = rounds('import', lambda: rig.http('POST', '/chats/nothing')); check(c == 2, 'left out after two', c)
        s = rig.importing(); print('  ', s); check(all(rig.saved(g) for g in good), 'the others are imported'); check(any(f['session_id'] == id for f in s['failed']), 'told of', s)
        check(rig.http('GET', '/sessions/%s/conversation' % id)[0] == 500 and up_for(rig, 2), 'opened: refused, and the engine stays'); rig.restart(); limit(rig, MORE); check(up_for(rig, 90), 'a further start stays up')
        # He goes on in it: memory enough now for Claude, then as before.
        limit(rig, 0); print('   resume', tried(lambda: rig.launch('claude', 'SAY bad-new', resume=id)), rig.has(id, 'bad-new', 60)); rig.settled(id); limit(rig, MORE); tried(lambda: rig.end(id))
        c = rounds('ended and opened again', lambda: rig.http('GET', '/sessions/%s/conversation' % id)); check(c == 0, 'once left out it stays out, also after it was used', '%d more crashes' % c)
        if rig.serve.poll() is not None: rig.start()
        limit(rig, 0); print('   ask again:', rig.import_all()); check('bad-old' in str(rig.saved(id)), 'asked for with enough memory it imports', rig.saved(id)); print('  ', rig.saved(id))
    finally: rig.close(); report('crasher')


def tried(run):
    try: return run()
    except Exception as e: return {'refused': repr(e)[:300]}


main()
