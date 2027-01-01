#!/usr/bin/env python3
"""The engine is killed twice (kill -9) while it reads one healthy old session's
file. That one is left out then. What does the user see when he opens it, and if
he resumes it, are the old words in the chat, now or after `import-chats`?
   ida_leftout.py claude|codex [stream|pty] [grown]
grown: the chat was whole before, and more was said outside of Workspacer."""
from ida_lib import *
import threading
provider = sys.argv[1]; how = (sys.argv[2:] or ['stream'])[0]; grown = 'grown' in sys.argv


def killed_while_reading(rig, id, nth):
    """Starts the engine, opens the session, and kills it once its note of
    reading `id` for the nth time is in chats.db."""
    seen = []
    def watch():
        end = time.time() + 25
        while time.time() < end and not seen:
            r = rig.one('select times, far from reading where chat=? and times=?', id, nth)
            if r and not str(r[0][0]).startswith('ERROR') and rig.serve and rig.serve.poll() is None: rig.serve.kill(); seen.append(r)
            time.sleep(0.002)
    w = threading.Thread(target=watch); w.start()
    try: rig.start(); rig.http('GET', '/sessions/%s/conversation' % id)
    except Exception as e: pass
    print('   chat then:', rig.saved(id)[:3]); w.join()
    if not seen: rig.serve.kill()
    rig.serve.wait(); rig.ws = None; return seen


def main():
    rig = IdaRig('ida-leftout-%s-%s%s' % (provider, how, '-grown' if grown else ''))
    try:
        rig.start(); id = rig.launch(provider, 'SAY first-old', transport=how); rig.has(id, 'first-old'); rig.settled(id)
        rig.say(id, 'SAY second-old'); rig.has(id, 'second-old'); rig.settled(id); rig.end(id); time.sleep(1); rig.stop()
        path = (glob.glob(rig.home + '/.codex/sessions/*/*/*/*.jsonl') if provider == 'codex' else [rig.file_of(id)])[0]
        # Long enough to be caught at: rows that say nothing, as tools leave many.
        if provider == 'claude':
            rows = [json.loads(l) for l in open(path)]; tip = [r for r in rows if r.get('uuid')][-1]['uuid']; f = open(path, 'a')
            for n in range(250000): f.write(json.dumps(dict(type='attachment', uuid=str(uuid.uuid4()), parentUuid=tip, isSidechain=False, timestamp=rows[-1].get('timestamp') or stamp(1), attachment=dict(type='hook', x='y' * 200))) + '\n')
            if grown:
                t = Tree('grown'); u = t.user(tip, 'said outside'); t.reply(u, 'answer outside'); f.write(t.lines())
            f.close(); more = ['answer outside'] if grown else []
        else:
            with open(path, 'a') as f:
                for n in range(250000): f.write(json.dumps({'timestamp': stamp(n), 'type': 'event_msg', 'payload': {'type': 'token_count', 'info': {'x': 'y' * 200}}}) + '\n')
            more = []
        want = ['first-old', 'second-old'] + more
        if not grown: [os.remove(p) for p in glob.glob(rig.root + '/data/chats.db*')]
        for n in (1, 2):
            print('kill %d while it was read: %s' % (n, killed_while_reading(rig, id, n)))
        rig.start(); time.sleep(13); s = rig.importing(); print('status', s); print('row in reading', rig.one('select * from reading'))
        st, r = rig.http('GET', '/sessions/%s/conversation' % id); got = str(r)
        check(all(w in got for w in want) or 'stopped' in got, 'opened: it has all or says why not', (st, got[:700])); print('   opened:', st, got[:300])
        bus = tried(lambda: rig.bus('sessions.conversation', {'sessionId': id})); print('   sessions.conversation:', str({k: v for k, v in bus.items() if k != 'items'} if isinstance(bus, dict) else bus)[:400])
        n = len(rig.requests()); print('   resume:', tried(lambda: rig.launch(provider, 'SAY new-words', resume=id, transport=how))); print('   answered', rig.has(id, 'new-words', 60)); rig.settled(id)
        sent = [q for q in rig.requests(n) if q['answer'].get('text') == 'new-words']; print('   the agent remembers', [w for w in want if sent and w in json.dumps(sent[-1]['turns'])])
        show = lambda: [str(t)[:40] for k, t in rig.chat(id) if k == 'assistant_text']
        check(show() == want + ['new-words'], 'resumed: all is in the chat', show()); rig.end(id); time.sleep(1); print('   status', rig.importing())
        check(show() == want + ['new-words'], 'stopped again', show())
        print('   cli:', rig.cli('import-chats').stdout.strip()[-300:]); s = rig.import_all(); print('   status', s); check(show() == want + ['new-words'], 'after import-chats', show())
        rig.restart(hard=False); time.sleep(12); check(show() == want + ['new-words'], 'after a restart', show()); print('   db', rig.saved(id)[:12], rig.one('select cursor from chats where session_id=?', id))
    finally: rig.close(); report('left out %s' % sys.argv[1:])


def tried(run):
    try: return run()
    except Exception as e: return 'REFUSED %r' % e



main()
