#!/usr/bin/env python3
"""A Codex fork whose file builds on its source's (history_base), and that one is
compressed and damaged, or the disk is full as it is unpacked: is it told, and
does the fork get its beginning once the file can be read again?
Also: what a long unpacking holds up, and what a kill in it leaves.   ida_base.py"""
from ida_lib import *
from ida_zst import packed, frame
import threading


def main():
    rig = IdaRig('ida-base'); mount = None
    try:
        rig.start(); forks = []
        for n in range(4):
            src = rig.launch('codex', 'SAY base-one-%d' % n); rig.has(src, 'base-one-%d' % n); rig.settled(src); rig.say(src, 'SAY base-two-%d' % n); rig.has(src, 'base-two-%d' % n); rig.settled(src)
            f = rig.bus('launch.fork', {'sessionId': src})['sessionId']; rig.settled(f); rig.say(f, 'SAY fork-said-%d' % n); check(rig.has(f, 'fork-said-%d' % n), 'fork %d answers' % n); rig.settled(f); forks.append((src, f)); rig.end(src); rig.end(f)
        time.sleep(1); rig.stop(); files = glob.glob(rig.home + '/.codex/sessions/*/*/*/*.jsonl')
        for p in files: print('  ', os.path.basename(p), 'builds on', (json.loads(open(p).readline())['payload'].get('history_base')))
        [os.remove(p) for p in glob.glob(rig.root + '/data/chats.db*')]
        threads = lambda id: json.load(open(rig.home + '/.workspacer/codex-threads/%s.json' % id))['thread_id']
        bases = {}
        for n, (src, f) in enumerate(forks):
            path = [p for p in files if threads(src) in p][0]; body = open(path, 'rb').read(); bases[n] = (path, body); os.remove(path)
            good = packed(body); open(path + '.zst', 'wb').write([good, good[:len(good) // 2], good, frame([body, (b' ', 2200 << 20)])][n])
            # Our own copies of the source are not to help either.
        for d in glob.glob(rig.root + '/data/transcripts/codex/*'): os.remove(d)
        c = rig.db(); c.execute('update sessions set transcript_copy=null'); c.commit(); c.close()
        rig.start(); s = rig.import_all(); print(s)
        for n, what in enumerate(('a good base', 'a base cut in half', 'a good base', 'a base of over 2 GB')):
            src, f = forks[n]; got = str(rig.saved(f)); whole = 'base-one-%d' % n in got; told = [x['why'][:90] for x in s['failed'] if x['session_id'] == f]
            check(whole or told, '%s: the fork has its beginning or it is told why not' % what, (rig.saved(f), 'told', told, 'status of GET conversation', rig.http('GET', '/sessions/%s/conversation' % f)[0]))
        for n in (1, 3): open(bases[n][0] + '.zst', 'wb').write(packed(bases[n][1]))
        s = rig.import_all()
        for n in (1, 3): check('base-one-%d' % n in str(rig.saved(forks[n][1])), 'fork %d has its beginning once the base can be read' % n, rig.saved(forks[n][1]))
        # The disk is full just where files are unpacked.
        rig.stop(); [os.remove(p) for p in glob.glob(rig.root + '/data/chats.db*')]; mount = rig.root + '/data/transcripts'; subprocess.run(['mount', '-t', 'tmpfs', '-o', 'size=8k', 'none', mount], check=True)
        rig.start(); s = rig.import_all(); print({k: v for k, v in s.items() if k != 'failed'}, [x['why'][:150] for x in s['failed']]); got = str(rig.saved(forks[0][1])); told = [x for x in s['failed'] if x['session_id'] == forks[0][1]]
        check('base-one-0' in got or told, 'full disk: the fork has its beginning or it is told', rig.saved(forks[0][1])); print('left in the folder:', os.listdir(mount))
        rig.stop(); subprocess.run(['umount', mount], check=True); mount = None; rig.start(); s = rig.import_all(); check('base-one-0' in str(rig.saved(forks[0][1])), 'full disk over: the fork has its beginning', rig.saved(forks[0][1])); check('base-one-0' in str(rig.saved(forks[0][0])), 'full disk over: the source itself', rig.saved(forks[0][0]))
        # While a big one is unpacked: another Codex starts; kill -9 in it.
        rig.stop(); [os.remove(p) for p in glob.glob(rig.root + '/data/chats.db*')]; path, body = bases[0]; open(path + '.zst', 'wb').write(frame([body, (b' ', 3 << 30)]))
        rig.start(); rig.http('POST', '/chats/import'); time.sleep(0.5); big = glob.glob(mount_ := rig.root + '/data/transcripts/unpacked/*'); print('unpacking', [(os.path.basename(p)[-20:], os.path.getsize(p) >> 20) for p in big])
        t = time.time(); x = rig.launch('codex', 'SAY beside-unpacking'); ok = rig.has(x, 'beside-unpacking', 90); print('a new Codex answered: %s after %.1f s; import running %s' % (ok, time.time() - t, rig.importing()['running']))
        rig.import_all(200); rig.http('POST', '/chats/import'); time.sleep(0.5); rig.kill(); left = glob.glob(rig.root + '/data/transcripts/unpacked/*'); print('after the kill', [os.path.getsize(p) >> 20 for p in left]); rig.start(); time.sleep(1); check(not glob.glob(rig.root + '/data/transcripts/unpacked/*'), 'a kill while unpacking leaves nothing after the next start')
    finally:
        rig.close()
        if mount: subprocess.run(['umount', mount])
        report('base')


main()
