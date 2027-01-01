#!/usr/bin/env python3
"""A Codex fork and the file it builds on (history_base), when that is not as it
should be as the chats are imported anew. What is shown, told, and what comes of
it once the file is whole again, when asked, opened or resumed.
   fork_base.py gone|dir|torn|dangling|cut|cut_resume|cut_resume_repaired|full_resume|full_resume_twice|full_resume_source|family|delete"""
import sys; sys.path.insert(0, '/home/user/rev/ida')
from ida_lib import *
from ida_zst import packed
case = sys.argv[1]


def tried(run):
    try: return run()
    except Exception as e: return 'REFUSED %r' % e


def main():
    rig = IdaRig('fb-' + case); mount = None
    if os.path.basename(BIN) == 'c27':     # has no import: it reads the files
        rig.importing = rig.import_all = lambda *a: dict(saved=None, waiting=None, gone=None, failed=[], running=False)
    try:
        rig.start(); src = rig.launch('codex', 'SAY base-one'); rig.has(src, 'base-one'); rig.settled(src); rig.say(src, 'SAY base-two'); rig.has(src, 'base-two'); rig.settled(src)
        def fork(of, word):
            f = rig.bus('launch.fork', {'sessionId': of})['sessionId']; rig.settled(f); rig.say(f, 'SAY ' + word); check(rig.has(f, word), word + ' answers'); rig.settled(f); return f
        forks = {fork(src, 'fork-a'): ['base-one', 'base-two', 'fork-a']}
        if case == 'family':
            a = list(forks)[0]; forks[fork(src, 'fork-b')] = ['base-one', 'base-two', 'fork-b']; forks[fork(a, 'fork-aa')] = ['base-one', 'base-two', 'fork-a', 'fork-aa']
        for s in [src, *forks]: rig.end(s)
        time.sleep(1); rig.stop(); thread = json.load(open(rig.home + '/.workspacer/codex-threads/%s.json' % src))['thread_id']
        path = [p for p in glob.glob(rig.home + '/.codex/sessions/*/*/*/*.jsonl') if thread in p][0]; body = open(path, 'rb').read(); os.remove(path)
        def drop_chats():
            [os.remove(p) for p in glob.glob(rig.root + '/data/chats.db*')]; [os.remove(p) for p in glob.glob(rig.root + '/data/transcripts/codex/*')]
            c = rig.db(); c.execute('update sessions set transcript_copy=null'); c.commit(); c.close()
        drop_chats()
        if case == 'dir': os.mkdir(path)
        if case == 'torn': open(path, 'wb').write(body[:len(body) * 2 // 3] + b'\xff\x00\n{"a')
        if case == 'dangling': os.symlink('/nonexistent/x.jsonl', path)
        good = packed(body); broken = case.startswith('cut') or case in ('family', 'delete')
        if broken: open(path + '.zst', 'wb').write(good[:len(good) // 2])
        if case.startswith('full_resume'):
            open(path + '.zst', 'wb').write(good); mount = rig.root + '/data/transcripts'; os.makedirs(mount, exist_ok=True); subprocess.run(['mount', '-t', 'tmpfs', '-o', 'size=8k', 'none', mount], check=True)
        def repair():
            nonlocal mount
            if os.path.isdir(path) and not os.path.islink(path): os.rmdir(path)
            elif os.path.lexists(path): os.remove(path)
            if mount: subprocess.run(['umount', mount]); mount = None
            if os.path.exists(path + '.zst'): open(path + '.zst', 'wb').write(good)
            else: open(path, 'wb').write(body)
        words = lambda id: [str(t) for k, t in rig.saved(id) if k == 'assistant_text']; shown = lambda id: [str(t) for k, t in rig.chat(id) if k == 'assistant_text']
        say = lambda what: print('   %s: %s' % (what, (lambda s: ({k: s[k] for k in ('saved', 'waiting', 'gone')}, [(x['session_id'][:8], x['why'][:140]) for x in s['failed']]))(rig.importing())), flush=True)
        rig.start(); t = time.time(); rig.import_all(); say('imported')
        for f, want in forks.items():
            got = rig.http('GET', '/sessions/%s/conversation' % f); print('   %s opened: %s %s' % (want[-1], got[0], shown(f) or str(got[1])[:200])); print('      saved', words(f))
            check(want[-1] in str(got[1]), 'the words of the fork %s itself are shown' % want[-1], got)
        f, want = list(forks.items())[0]
        if case.endswith('source'): f, want = src, ['base-one', 'base-two']; forks[src] = want
        for nth in range(('resume' in case) + case.endswith('twice')):
            word = 'after-resume-%d' % nth
            print('   resume', tried(lambda: rig.launch('codex', 'SAY ' + word, resume=f))); ok = rig.has(f, word, 40); print('   answered', ok, 'row', rig.row(f).get('mode'), rig.row(f).get('last_error')); rig.settled(f); print('   shown', shown(f)); want += [word] if ok else []
            print('   files', [os.path.basename(p)[-50:] for p in glob.glob(rig.home + '/.codex/sessions/*/*/*/*')]); tried(lambda: rig.end(f)); time.sleep(1); say('ended'); print('   shown', shown(f))
        if case == 'delete':
            for id in [f, src]: print('   delete', tried(lambda: rig.bus('sessions.forget', {'sessionId': id})))
            time.sleep(1); say('deleted'); print('   notes', rig.one('select * from imports'), rig.one('select * from reading')); repair(); rig.import_all(); say('imported again'); check(not words(f) and not words(src), 'deleted stays so', (words(f), words(src))); rig.restart(hard=False); rig.import_all(); check(not words(f) and not words(src) and not rig.one('select * from imports') , 'also after a restart', (words(f), rig.one('select * from imports'))); return
        repair(); [print('   repaired, opened', w[-1], shown(i)) for i, w in forks.items()]; say('opened after the repair')
        for i, w in forks.items(): check(shown(i) == w, 'opened after the repair: %s' % w[-1], shown(i))
        rig.import_all(); say('asked again')
        for i, w in forks.items(): check(shown(i) == w and words(i) == w, 'asked for after the repair: %s' % w[-1], shown(i))
        check(case.endswith('source') or words(src) == ['base-one', 'base-two'], 'the source', words(src)); rig.restart(hard=False); rig.import_all(); check(not rig.importing()['failed'], 'nothing told of any more', rig.importing())
    finally:
        rig.close()
        if mount: subprocess.run(['umount', mount])
        print('panics', open(rig.root + '/serve.log').read().count('panicked')); report('fork_base ' + case)


main()
