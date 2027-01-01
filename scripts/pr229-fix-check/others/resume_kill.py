#!/usr/bin/env python3
"""A session whose file ended the engine twice is resumed in the app, which
reads it once more, and that ends the engine too. What do the next start, the
next resume, and a use of the session do?   resume_kill.py claude|codex"""
import sys; sys.path.insert(0, '/home/user/rev/ida')
from ida_lib import *
import threading
provider = sys.argv[1]


def main():
    rig = IdaRig('resume-kill')
    def killed(what, nth):
        """Ends the engine as soon as it notes that it reads the file for the nth time."""
        seen = []
        def watch():
            end = time.time() + 30
            while time.time() < end and not seen:
                r = rig.one('select times from reading where chat=? and times=?', id, nth)
                if r == [(nth,)] and rig.serve.poll() is None: rig.serve.kill(); seen.append(r)
                time.sleep(0.002)
        w = threading.Thread(target=watch); w.start()
        try: what()
        except Exception as e: print('   ', repr(e)[:100])
        w.join(); rig.ws = None
        if seen: rig.serve.wait(30)
        return bool(seen)
    def up(run=None):
        if rig.serve.poll() is not None: rig.start()
        if run: run()
    try:
        rig.start(); id = rig.launch(provider, 'SAY first-old'); rig.has(id, 'first-old'); rig.settled(id); rig.end(id); time.sleep(1); rig.stop()
        if provider == 'claude':
            path = rig.file_of(id); tip = [r for r in map(json.loads, open(path)) if r.get('uuid')][-1]['uuid']; row = lambda n: dict(type='attachment', uuid=str(uuid.uuid4()), parentUuid=tip, isSidechain=False, timestamp=stamp(1), attachment=dict(type='hook', x='y' * 200))
        else: path = glob.glob(rig.home + '/.codex/sessions/*/*/*/*.jsonl')[0]; row = lambda n: {'timestamp': stamp(n), 'type': 'event_msg', 'payload': {'type': 'token_count', 'info': {'x': 'y' * 200}}}
        with open(path, 'a') as f: f.writelines(json.dumps(row(n)) + '\n' for n in range(250000))
        [os.remove(p) for p in glob.glob(rig.root + '/data/chats.db*')]; look = lambda: rig.http('GET', '/sessions/%s/conversation' % id)
        for n in (1, 2): check(killed(lambda: up(look), n), 'killed while it was read, %d' % n)
        up(); check(killed(lambda: rig.launch(provider, 'SAY lost-maybe', resume=id), 3), 'resumed: read once more, and killed in that')
        up(); time.sleep(13); print('   background', rig.importing(), rig.one('select * from reading')); check(rig.one('select times from reading') == [(3,)], 'not read again by itself')
        print('   resume', rig.launch(provider, 'SAY new-words', resume=id), rig.has(id, 'new-words', 60), rig.settled(id)); print('   chat', [(k, str(t)[:150]) for k, t in rig.chat(id)], rig.one('select * from reading')); check('missing here' in str(rig.chat(id)), 'it is told in the chat')
        rig.end(id); time.sleep(1); look(); print('   ended', [(k, str(t)[:60]) for k, t in rig.chat(id)], rig.one('select * from reading')); check(rig.one('select times from reading') == [(3,)], 'used and ended: still not read by itself', rig.one('select * from reading'))
        rig.restart(); time.sleep(13); check(rig.one('select times from reading') == [(3,)] and rig.importing()['failed'], 'nor after a start', (rig.one('select * from reading'), rig.importing()))
        s = rig.import_all(); print('   asked', s, [(k, str(t)[:60]) for k, t in rig.chat(id)], 'provider', rig.one('select provider, session_id from chats')); check('first-old' in str(rig.chat(id)), 'asked for: it has the old words', rig.chat(id)); check(not rig.one('select * from reading') and not s['failed'], 'and nothing is told of any more')
    finally: rig.close(); print('panics', open(rig.root + '/serve.log').read().count('panicked')); report('resume kill ' + provider)


main()
