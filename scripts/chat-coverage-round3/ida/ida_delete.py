#!/usr/bin/env python3
"""Delete from History of a real Claude session with three /clears, a subagent in
its second part, a fork of it and a session beside it. Every word of it has to go
from Workspacer's folder and stay gone; the others' stay.
   ida_delete.py stream|pty [kill]     kill: the delete is cut by kill -9, 12 times"""
from ida_lib import *
how = sys.argv[1]; cut = 'kill' in sys.argv


def claude(rig, tag, clears=3, sub=True):
    id = rig.launch('claude', 'q-%s-0\nSAY a-%s-0' % (tag, tag), transport=how); assert rig.has(id, 'a-%s-0' % tag); rig.settled(id)
    for n in range(1, clears + 1):
        rig.say(id, '/clear'); time.sleep(2.5); rig.settled(id, 10)
        call = 'CALL Agent ' + json.dumps({'description': 'look', 'prompt': 'SAY kid-%s' % tag, 'subagent_type': 'general-purpose'}) + '\n' if n == 1 and sub else ''
        rig.say(id, 'q-%s-%d\n%sSAY a-%s-%d' % (tag, n, call, tag, n)); ok = rig.has(id, 'a-%s-%d' % (tag, n), 40); rig.settled(id); assert ok, rig.chat(id)
    return id


def words(tag, clears=3): return ['a-%s-%d' % (tag, n) for n in range(clears + 1)] + ['q-%s-%d' % (tag, n) for n in range(clears + 1)] + ['kid-' + tag]


def files(rig): return sorted(glob.glob(rig.home + '/.claude/projects/**/*.jsonl', recursive=True))


def gone(rig, when, id, tag, near):
    left = [x for x in rig.left_behind(*words(tag)) if not x[0].endswith('.log')]; end = time.time() + 6
    while left and time.time() < end: time.sleep(0.5); left = rig.left_behind(*words(tag))
    check(not left, when + ': no word of it is in the data folder', left)
    everywhere = {m: json.dumps(tried(lambda: rig.bus(m, p))) for m, p in (('sessions.history', {}), ('sessions.recent', {}), ('sessions.forDirectory', {'cwd': rig.project}), ('sessions.snapshots', {}), ('sessions.outside', {}), ('sessions.search', {'query': 'a-%s-0' % tag}))}
    check(not [m for m, t in everywhere.items() if id in t], when + ': in no list', [(m, t[max(0, t.find(id) - 200):][:400]) for m, t in everywhere.items() if id in t])
    hint = [m for m, t in everywhere.items() if 'a-%s-' % tag in t.replace('"query": "a-%s-0"' % tag, '') or 'q-%s-' % tag in t]
    print('   lists that name its words:', [(m, everywhere[m][:600]) for m in hint])
    st, r = rig.http('GET', '/sessions/%s/conversation' % id); check(st == 404 or not r.get('items'), when + ': nothing to read', str((st, r))[:300])
    for other, want in near: check(all(w in str(rig.chat(other)) for w in want), when + ': the other one has all of its own', rig.chat(other))


def tried(run):
    try: return run()
    except Exception as e: return 'REFUSED %r' % e


def main():
    rig = IdaRig('ida-delete-' + how + ('-kill' if cut else ''))
    try:
        rig.start()
        if cut:
            for k in range(12):
                id = claude(rig, 'cut%d' % k, clears=1, sub=False); rig.end(id); time.sleep(0.6); wait = 0.009 + k * 0.0013
                threading.Thread(target=lambda: tried(lambda: rig.http('POST', '/sessions/%s/forget' % id, {})), daemon=True).start(); time.sleep(wait); rig.kill()
                was = (rig.one('select id from sessions where id=?', id, db='state'), len(rig.saved(id)), rig.one('select * from begun_deletes', db='state')); rig.start(); time.sleep(0.3)
                there = len(rig.one('select id from sessions where id=?', id, db='state')); chat = len(rig.saved(id)); left = [x for x in rig.left_behind('a-cut%d-' % k) if x[0] != 'data/x']
                check((there == 1 and chat == 5) or (there == 0 and chat == 0), 'cut after %d ms: all there or all gone' % (wait * 1000), (was, there, chat, left)); print('     was', was, '-> row', there, 'items', chat, left if not there else '')
                if there: print('     again:', rig.http('POST', '/sessions/%s/forget' % id, {})); time.sleep(0.5)
                left = rig.left_behind('a-cut%d-' % k); check(not left, 'nothing left', left)
            time.sleep(13); check(not rig.one('select session_id from chats'), 'nothing comes back with the background import', rig.one('select session_id from chats')); return
        id = claude(rig, 'del'); near = claude(rig, 'near', 1, False); fork = rig.bus('launch.fork', {'sessionId': id})['sessionId']; rig.settled(fork); rig.say(fork, 'q-fork\nSAY a-fork'); rig.has(fork, 'a-fork'); rig.settled(fork); forked = [str(t) for _, t in rig.chat(fork)]; print('   the fork shows', forked)
        rig.say(near, 'SAY near-more'); rig.end(id); time.sleep(1); row = rig.one('select transcript_path, earlier_transcripts, transcript_copy, subagents from sessions where id=?', id, db='state')[0]; print('   row:', str(row)[:900]); print('   outside lists:', json.dumps(tried(lambda: rig.bus('sessions.outside', {})))[:600])
        check(len(json.loads(row[1] or '[]')) == 3, 'the row has the three files before', row[1]); print('   words before in', sorted({f for f, _ in rig.left_behind(*words('del'))})); was = files(rig)
        check(rig.saved(id, [k['id'] for k in json.loads(row[3] or '[]')][0]) if row[3] else False, 'its subagent has a chat', row[3])
        running = tried(lambda: rig.bus('sessions.forget', {'sessionId': near})); print('   delete of a running one:', running)
        r = tried(lambda: rig.bus('sessions.forget', {'sessionId': id})); print('   delete:', r)
        # The fork's own chat has the words, as it is a copy: it goes as well, later.
        rig.end(fork); time.sleep(0.5); check([str(t) for _, t in rig.chat(fork)][:len(forked)] == forked, 'the fork has its copy of it still', rig.chat(fork)); print('   fork deleted', tried(lambda: rig.bus('sessions.forget', {'sessionId': fork})))
        others = [(near, words('near', 1)[:4])]; gone(rig, 'at once', id, 'del', others); check(files(rig) == was, "the agent's own files stay, as is said", set(was) - set(files(rig)))
        rig.restart(hard=False); gone(rig, 'restarted', id, 'del', others); print('   import asked:', rig.import_all()); time.sleep(1); gone(rig, 'after an import of all', id, 'del', others); rig.restart(); time.sleep(13); gone(rig, 'killed, and after the background import', id, 'del', others)
    finally: rig.close(); report('delete %s' % sys.argv[1:])


import threading
main()
