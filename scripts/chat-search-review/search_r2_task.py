"""Round 2: whose words the task of an agent's agent is: live, killed, forked, after the first message was taken back."""
from agents_lib import *
import search_oracle as o
rig = AgentsRig('r2task'); rig.start()
def hits(q): return [(h['session_id'][:8], h['kind'], h['snippet'][:90]) for h in rig.bus('sessions.search', dict(query=q))['results']]
def users(id): return [i['text'] for i in rig.items(id) if i['kind'] == 'user_message']
try:
    j = rig.bus('lookout.open', {}, timeout=200)['sessionId']; rig.say(j, 'hello\nSAY hi-juno'); rig.has(j, 'hi-juno', 60)
    before = {s['sessionId'] for s in rig.bus('sessions.snapshots', {})}
    for prov in ('codex', 'claude'): rig.say(j, 'start one\nCALL spawn_agent {"provider":"%s","cwd":"%s","message":"child task wombat %s\\nSAY bilby-%s-done"}\nSAY juno-spawned-%s' % (prov, rig.project, prov, prov, prov)); rig.has(j, 'juno-spawned-' + prov, 60); time.sleep(8)
    kids = [(s['sessionId'], s['provider']) for s in rig.bus('sessions.snapshots', {}) if s['sessionId'] not in before]; print('kids', kids)
    show = lambda ph: [print(ph, q, *hits(q), sep='\n    ') for q in ('"child task"', 'quoll', '"not instructions"', '"agents you started"', 'Noted')]
    for k, _ in kids: rig.settled(k); rig.say(k, 'mine is the quoll\nSAY ok-quoll'); rig.has(k, 'ok-quoll', 40); rig.settled(k)
    show('live'); rig.restart(); show('killed')
    for k, p in kids:
        try: f = rig.bus('sessions.fork' if p == 'x' else 'launch.spawn', dict(provider=p, cwd=rig.project, skipPermissions=True, forkSessionId=k, message='fork words potoroo')); print('fork', p, f.get('sessionId'))
        except Exception as e: print('fork', p, str(e)[:200])
    time.sleep(10); show('forked'); print(*hits('potoroo'), sep='\n   ')
    for k, _ in kids: print(k[:8], users(k))
    print('audit', o.audit(rig, o.chats(rig, [k for k, _ in kids]), ['wombat', 'quoll', 'bilby']))
finally: rig.close()
