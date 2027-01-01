#!/usr/bin/env python3
"""Subagents from before a /clear: can their chats be read while it runs, once
stopped, after a restart, after the import, with the agent's files gone; and
does a delete take them?   ida_kids.py stream|pty"""
from ida_lib import *
how = sys.argv[1]; rig = IdaRig('ida-kids-' + how)
def sub(tag): return 'CALL Agent ' + json.dumps({'description': tag, 'prompt': 'SAY ' + tag, 'subagent_type': 'general-purpose'})
try:
    rig.start(); id = rig.launch('claude', 'one\n%s\nSAY a-0' % sub('kid-zero'), transport=how); rig.has(id, 'a-0'); rig.settled(id); time.sleep(1); rig.say(id, '/clear'); time.sleep(3)
    rig.say(id, 'two\n%s\nSAY a-1' % sub('kid-one')); rig.has(id, 'a-1'); rig.settled(id); time.sleep(1); rig.say(id, '/clear'); time.sleep(3); rig.say(id, 'three\nSAY a-2'); rig.has(id, 'a-2'); rig.settled(id)
    def look(when):
        kids = rig.row(id).get('subagents') or []; read = {k['id']: rig.http('GET', '/sessions/%s/subagents/%s/conversation' % (id, k['id'])) for k in kids}
        check(len(kids) == 2 and all(w in str(read) for w in ("'kid-zero'", "'kid-one'")), when, (len(kids), {k: (v[0], str(v[1].get('error') or [i.get('text') for i in v[1]['items']])[:80]) for k, v in read.items()}))
    look('running'); rig.end(id); time.sleep(1); look('stopped'); rig.restart(hard=False); look('restarted'); time.sleep(12); print(rig.one('select session_id, agent_id, seq from chats')); look('imported')
    time.sleep(45); look('a minute after its end'); rig.stop(); [os.remove(f) for f in glob.glob(rig.root + '/data/chats.db*')]; rig.start(); time.sleep(13); print(rig.one('select session_id, agent_id, seq from chats')); look('imported anew'); shutil.move(rig.home + '/.claude/projects', rig.home + '/away'); look('files gone'); shutil.move(rig.home + '/away', rig.home + '/.claude/projects')
    print(rig.bus('sessions.forget', {'sessionId': id})); time.sleep(1); check(not [x for x in rig.left_behind('kid-zero', 'kid-one') if 'shims/bin' not in x[0]], 'deleted whole', [x for x in rig.left_behind('kid-zero', 'kid-one') if 'shims/bin' not in x[0]]); time.sleep(13); check(not rig.one('select session_id from chats'), 'stays deleted')
finally: rig.close(); report('kids ' + how)
