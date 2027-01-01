#!/usr/bin/env python3
"""Sessions in the app in one folder on an older version: one says something, /clear, says something; then the version under
test. Are the words behind the /clear in any chat of the list: taken over, stopped, resumed?
   app_cleared.py c27|d86 [two] [first] [kill] [pty] [forget]   forget: the sessions the old version made are deleted before the stop; two: another session is open in the folder; first: begun on the version under test"""
from clib_here import *
old = sys.argv[1]; has = lambda x: x in sys.argv; T = 'pty' if has('pty') else 'stream'; NEWBIN = rig_module.BIN; rig = CRig('appcleared-%s-%s' % ('-'.join(sys.argv[1:]), BUILD))
def turn(s, resume=False):
    w, t = s.prompt(); rig.launch('claude', t, resume=s.id, transport=T) if resume else rig.say(s.id, t); until(lambda: any(r['answer'].get('text') == 'said-' + w for r in rig.requests()), 20); time.sleep(.3); rig.settled(s.id, 6); return w
def look(when):
    time.sleep(1.5); st, rows = rig.http('GET', '/history'); rows = (rows if isinstance(rows, list) else rows.get('sessions', [])) + rig.http('GET', '/sessions')[1]
    chats = {x: [w for k, t in rig.chat(x) for w in words(k, str(t))] for x in {r.get('id') or r.get('session_id') for r in rows}}; inf = sorted({w for v in rig.files().values() for w in v if '-aa-' in w})
    own = [w for w in inf if w not in chats.get(aa.id, [])]; no = [w for w in inf if not any(w in c for c in chats.values())]; d = rig.rowdb(aa.id) or {}
    say_(not no, when + ': all words are in some chat', 'in none: %s' % no); print('     not in its own: %s; row %s, earlier %s' % (own, str(d.get('transcript_path'))[-41:-33], re.findall(r'([0-9a-f]{8})-[0-9a-f-]{27}\.jsonl', str(d.get('earlier_transcripts')))))
try:
    if not has('first'): rig_module.BIN = '/home/user/rev/bin/' + old
    rig.start(); bb, aa = ss = [S(rig, n, T) for n in ('bb', 'aa')]
    for s in ss if has('two') else [aa]: w, t = s.prompt(); s.id = rig.launch('claude', t, transport=T); rig.has(s.id, 'said-' + w); rig.settled(s.id)
    if has('first'): rig.stop(); rig_module.BIN = '/home/user/rev/bin/' + old; rig.start(); time.sleep(1); turn(aa, True)
    rig.say(aa.id, '/clear'); time.sleep(2.5); turn(aa); look('on ' + old)
    rig.kill() if has('kill') else rig.stop(); rig_module.BIN = NEWBIN; rig.start(); time.sleep(3); look('taken over')
    if (rig.row(aa.id) or {}).get('mode') not in ('stopped', None): turn(aa); look('a turn on'); rig.end(aa.id)
    if has('forget'):
        mine = {aa.id, bb.id}
        for r in rig.http('GET', '/sessions')[1]:
            if r['session_id'] not in mine: print('     deleted', r['session_id'][:8], str(rig.bus('sessions.forget', {'sessionId': r['session_id']}))[:80])
        print('     files left', {k[:8]: v for k, v in rig.files().items()})
    look('stopped'); turn(aa, True); look('resumed'); print('files', {k[:8]: v for k, v in rig.files().items()})
finally: done(rig)
