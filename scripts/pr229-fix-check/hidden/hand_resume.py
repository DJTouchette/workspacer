#!/usr/bin/env python3
"""A conversation the user began by hand (its row comes from hooks for every
Claude), and a terminal begun before or after it in which they then type
/resume <that conversation>. Is it still listed, and is it there after the
terminal is deleted?   hand_resume.py earlier|later [H_OLDER for the first part]"""
from hlib import *
mode = sys.argv[1]; rig = CRig('hand-%s-%s-%s' % (mode, OLDER, NEXT)); N = {}; x = str(uuid.uuid4()); N[x] = 'HAND'
def hand():
    h = Hand(rig, '--session-id', x); print('by hand', h.ask(1)); time.sleep(1); print(h.ask(2)); time.sleep(1); h.quit(); time.sleep(1)
try:
    use(OLDER); rig.start(); global_hooks(rig)
    if mode == 'later': hand(); time.sleep(1)
    t = S(rig, 'tt', 'pty').begin(); N[t.id] = 'T'; t.end(); rig.restart(hard=False); time.sleep(1)
    if mode == 'earlier': hand()
    show(rig, N, 'before the update'); rig.stop(); use(NEXT); rig.start(); import_all(rig)
    say_(x in lists(rig)['history'], 'updated: the conversation by hand is in History'); show(rig, N, 'updated')
    t.resume(); keys(rig, t.id, '/resume ' + x); until(lambda: t.file() == x, 10); time.sleep(2); typed(t); time.sleep(2); show(rig, N, 'typed /resume'); print(events(rig, N))
    say_(x in lists(rig)['history'], 'after /resume: in History'); t.end(); time.sleep(1); rig.restart(hard=False); import_all(rig); show(rig, N, 'restarted')
    L = lists(rig); say_(x in L['history'], 'restarted: in History', L); say_(x in L['live'], 'restarted: in the session list')
    say_(rig.http('POST', '/history/known', {'ids': [x]})[1], 'known', ''); outside = lambda: [c.get('id') for c in rig.bus('sessions.outside', {})['conversations']]; print('offered as from outside', x in outside())
    copy = (rows(rig)[x] or {}).get('transcript_copy'); copy = copy and json.loads(copy)['copy']; print('copy', copy, copy and os.path.exists(copy))
    print('delete T', forget(rig, t.id)); time.sleep(1); show(rig, N, 'T deleted'); say_(x in rows(rig), 'its row is there after T was deleted'); say_(not copy or os.path.exists(copy), 'the copy of its transcript too')
    rig.restart(); import_all(rig); L = lists(rig); say_(x in L['history'], 'it is in History after that and a start'); print('offered as from outside', x in outside()); panics(rig)
finally: done(rig)
