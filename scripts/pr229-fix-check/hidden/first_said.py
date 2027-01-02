#!/usr/bin/env python3
"""T of first-later has an empty chat and no conversation. It is resumed with a message, which Claude never gets. Does the
chat keep it over a start?   H_NEXT=e8 first_said.py [pause before the stop, 3] [noimport] [hard]"""
from keep import *
pause = float((sys.argv[1:] or ['3'])[0]); b = NEXT; f = restore('first-later', 'c27', STORE + '/first-later-c27.tgz'); rig = f.rig; t = next(s for s in f.ss if s.label == 'T')
def dump(when):
    print('  %-22s' % when, 'chat', [(k, x[:30]) for k, x, _ in item_list(rig, t.id)], '| chats.db', [(r['k'], r['seq'], r['cursor'] and r['cursor'][:160]) for r in chats(rig, 'select (select group_concat(kind) from items i where i.chat=c.rowid) k, seq, cursor from chats c where session_id=?', t.id)], '| imports', [(r['state'], r['why']) for r in chats(rig, 'select * from imports where session_id=?', t.id)], '| unsent', [(r['text'][:12], r['step']) for r in sql(rig, 'select * from unsent where session_id=?', t.id)], '| listed', t.id in lists_of(rig), flush=True)
    r = rig.http('GET', '/sessions/%s/conversation' % t.id); print('      reply', r[0], {k: v for k, v in (r[1] if isinstance(r[1], dict) else {}).items() if k != 'items'}, '| row', {k: (os.path.basename(str(v)) if 'transcript' in k else v) for k, v in sql(rig, 'select * from sessions where id=?', t.id)[0].items() if k in ('transcript_path', 'earlier_transcripts', 'user_prompt_count', 'stop_reason', 'provider', 'transport', 'ended_at', 'first_prompt')}, '| state', {k: rig.row(t.id).get(k) for k in ('mode', 'transcript_path', 'user_prompts')}, '| last items', chats(rig, 'select id, seq, kind, at, source, substr(body,1,140) b from items where chat=(select rowid from chats where session_id=? and agent_id="")', t.id) if chats(rig, 'select 1 from chats where session_id=?', t.id) else None, flush=True)
try:
    use(b); rig.start(); 'noimport' in sys.argv or import_all(rig); time.sleep(1); dump('updated'); t0 = time.time()
    try: rig.launch('claude', 'ask-tt-92x\nSAY said-tt-92x', resume=t.id, transport='pty')
    except Refused as e: print('  refused', str(e)[:150])
    for _ in range(int(os.environ.get('H_POLL', 0))): time.sleep(.3)
    time.sleep(pause)
    if os.environ.get('H_LOOK', '1') == '1': dump('resumed +%.1f s' % (time.time() - t0))
    rig.kill() if 'hard' in sys.argv else rig.stop(); print('  down:', [(r['k'], r['seq']) for r in chats(rig, 'select (select group_concat(kind) from items i where i.chat=c.rowid) k, seq from chats c where session_id=?', t.id)], 'unsent', len(sql(rig, 'select * from unsent where session_id=?', t.id))); shutil.copytree(rig.root + '/data', '/home/user/rev/logs/hidden/e8/first_said-%s' % '-'.join(sys.argv[1:]), dirs_exist_ok=True); rig.start(); time.sleep(5); print('  after 5 s, nobody looked:', [(r['k'], r['seq']) for r in chats(rig, 'select (select group_concat(kind) from items i where i.chat=c.rowid) k, seq from chats c where session_id=?', t.id)]); dump('a start'); import_all(rig); time.sleep(1); dump('an import'); ok = any('ask-tt-92x' in x for k, x, _ in item_list(rig, t.id)); say_(ok, 'the message is still there %s' % sys.argv[1:])
finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
