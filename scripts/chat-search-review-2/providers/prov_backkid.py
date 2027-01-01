"""prov_backkid.py codex|codex:pty|claude:pty: subagents and going back. 1: a turn with a subagent stays, the turn after it is taken back before
anybody searched: are the subagent's words found? 2: the turn with the subagent itself is taken back: are its words still found?
Codex: sessions.revert; Claude terminal: the stand-in's /rewind."""
from search_life_lib import *
p, _, tr = sys.argv[1].partition(':'); rig = Rig('backkid-' + p + tr); more = {'transport': tr} if tr else {}
def turn(i, w, kid=None, first=False):
    call = '' if not kid else 'CHILD c%s 0 %s\n' % (kid, kid) if p == 'claude' else 'CALL multi_agent_v1/spawn_agent %s\n' % json.dumps({'message': 'SAY ' + kid})
    t = 'plum%s\n%sSAY pear%s' % (w, call, w)
    if first: i = rig.launch(p, t, **more)
    else: rig.say(i, t)
    rig.has(i, 'pear' + w) or print('   no answer', w); rig.settled(i); time.sleep(2.5); return i, t
def back(i, w, text):
    if p == 'claude': rig.say(i, '/rewind ' + text); time.sleep(1.5); turn(i, 'new' + w)
    else:
        u = [x for x in rig.items(i) if x['kind'] == 'user_message' and 'plum' + w in x['text']][-1]; print('   revert', str(rig.tried(lambda: rig.bus('sessions.revert', {'sessionId': i, 'userMessageId': u.get('uuid') or u.get('message_id')})))[:60])
def look(phase, i):
    r = {}
    for w in ('kitkeep', 'kitgone', 'pearone', 'peargone'):
        h, inc = find(rig, w); h = [x for x in h if x['session_id'] == i]; r[w] = '%d%s' % (len(h), ' (%s)' % ','.join(sorted({'sub' if x.get('agent_id') else 'main' for x in h})) if h else '') + (' incomplete' if inc else '')
        for x in h[:1]:
            if x.get('agent_id'): st, c = rig.http('GET', '/sessions/%s/subagents/%s/conversation' % (i, x['agent_id'])); r[w] += ' opens %s' % st
    print('   %-34s %s   chat: %s' % (phase, r, [str(t)[:9] for k, t in rig.chat(i) if k == 'user_message']), flush=True)
try:
    rig.start(); find(rig, 'warm'); time.sleep(3)
    i, _ = turn(None, 'one', 'kitkeep', True); _, t = turn(i, 'two'); back(i, 'two', t); time.sleep(1); look('kept subagent, later turn back', i)
    if p == 'codex': turn(i, 'more'); look('... and went on', i)
    _, t = turn(i, 'gone', 'kitgone'); look('a second one', i); back(i, 'gone', t); time.sleep(1); look('its turn is taken back', i); rig.kill(); rig.start(); look('killed', i); rig.end(i); time.sleep(5.2); look('stopped', i); rig.http('POST', '/chats/import'); time.sleep(4); look('import', i)
    rig.kill(); [os.remove(f) for f in glob.glob(rig.root + '/data/chats.db*')]; rig.start(); o.until_indexed(rig, 30); look('no chats.db', i)
finally: over(rig)
