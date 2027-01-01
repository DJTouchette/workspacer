#!/usr/bin/env python3
"""Suspicions from reading the code, tried on a real build.
  pr3_suspects.py unreadable   chats.db cannot be opened: who says so, who says "empty"
  pr3_suspects.py emptyfork    a Claude or Codex fork in which nothing was said, after a restart
  pr3_suspects.py transcript   a slash command: in /conversation, and in /transcript
  pr3_suspects.py gone         a used session, never imported, whose file is gone"""
import glob, sqlite3, sys
import rig as R
from rig import *

part = sys.argv[1]; rig = Rig('suspects-' + part)


def show(what, run):
    try: said = run()
    except Exception as e: said = 'ERROR %s' % e
    print('  %-34s %s' % (what, (said if isinstance(said, str) else json.dumps(said, ensure_ascii=False))[:420].replace('\n', ' ')), flush=True)


def readers(id):
    for path in ('/conversation', '/transcript', '/find?q=kiwi'): show('GET ' + path, lambda: rig.http('GET', '/sessions/%s%s' % (id, path)))
    show('GET /search', lambda: rig.http('GET', '/search?q=kiwi'))
    show('POST handoff', lambda: rig.http('POST', '/sessions/%s/handoff' % id, {'no_persist': True}))
    for m, a in (('sessions.conversation', {}), ('sessions.transcript', {}), ('sessions.find', {'query': 'kiwi'}), ('sessions.search', {'query': 'kiwi'})): show(m, lambda: rig.bus(m, dict(a, **({} if m == 'sessions.search' else {'sessionId': id}))))
    for t in ('get_conversation', 'get_transcript'): show('mcp ' + t, lambda: rig.mcp_call(t, {'sessionId': id}))
    show('cli logs', lambda: (lambda p: p.stdout + p.stderr)(rig.cli('logs', id)))
    show('listed in /sessions', lambda: str(id in json.dumps(rig.http('GET', '/sessions'))))
    show('listed in sessions.recent', lambda: str(id in json.dumps(rig.bus('sessions.recent', {}))))


def begun(p):
    id = rig.launch(p, 'question-mango\nTOOL echo $((1000+1))-ran\nSAY answer-kiwi')
    assert rig.has(id, 'answer-kiwi'), rig.chat(id); rig.settled(id); return id


def main():
    if part == 'gone': new, R.BIN = R.BIN, os.environ['COV_OLD']
    rig.start()
    if part == 'transcript':
        id = begun('claude'); rig.say(id, '/context'); time.sleep(6)
        print('conversation kinds', [i['kind'] for i in rig.items(id)])
        t = rig.http('GET', '/sessions/%s/transcript' % id)[1]
        print('transcript blocks ', [m['content'][0]['type'] for m in t['messages']])
        return
    ids = {p: begun(p) for p in ('claude', 'codex')}
    if part == 'emptyfork':
        for p, src in ids.items():
            fork = rig.bus('launch.fork', {'sessionId': src})['sessionId']; time.sleep(4); rig.settled(fork)
            print(p, 'fork holds', rig.chat(fork)[-1:]); rig.end(fork); time.sleep(1)
            for when in ('stopped', 'stopped+restart'):
                if when != 'stopped': rig.kill(); rig.start(); time.sleep(3)
                print(p, when); show('chat', lambda: rig.chat(fork)[-1:]); show('never_written on the row', lambda: str(rig.row(fork).get('never_written')))
                show('listed in /sessions', lambda: str(fork in json.dumps(rig.http('GET', '/sessions')))); show('listed in recent', lambda: str(fork in json.dumps(rig.bus('sessions.recent', {}))))
            def resume():
                id = rig.launch(p, 'SAY fork-goes-on-plum', resume=fork); ok = rig.has(id, 'fork-goes-on-plum', 40)
                return 'goes on: %s, same id %s, mode %s, chat %s' % (ok, id == fork, rig.row(id).get('mode'), rig.chat(id)[-3:])
            show('resume with a message', resume)
        return
    for id in ids.values(): rig.end(id)
    time.sleep(1); rig.stop()
    if part == 'unreadable':
        for db in glob.glob(rig.root + '/data/*chats.db'):
            c = sqlite3.connect(db); v = c.execute('pragma user_version').fetchone()[0]; c.execute('pragma user_version=%d' % (v + 900)); c.commit(); c.close(); print('made of a later version:', db)
    if part == 'gone':
        for d in ('.claude/projects', '.codex/sessions'): shutil.rmtree(rig.home + '/' + d, ignore_errors=True)
        for d in glob.glob(rig.root + '/data/**/transcripts', recursive=True): print('copies dropped', d); shutil.rmtree(d)
        R.BIN = new
    rig.start(); time.sleep(14)
    if part == 'gone': show('sessions.chatImport', lambda: rig.bus('sessions.chatImport', {}))
    for p, id in ids.items():
        print(p); readers(id)
        if part == 'unreadable': show('fork', lambda: rig.bus('launch.fork', {'sessionId': id}))


if __name__ == '__main__':
    try: main()
    finally: rig.close()
