"""Whose words is the task an agent gives another: a child of an agent, of Juno, on a linked machine; resumed, killed, forked, its first
message taken back; and that a person's first message stays theirs.   tasks.py"""
from linked_lib import *
from juno_common import config
pair = Pair('tasks'); a, b = pair.a, pair.b
cfg = json.loads(open(a.config + '/config.yaml').read()); cfg['agents'] = {'lookout': {'provider': 'codex'}}; open(a.config + '/config.yaml', 'w').write(json.dumps(cfg))
def who(rig, q, s, **p): return [(h['kind'], h['snippet'][:46]) for h in rig.bus('sessions.search', dict(query=q, **p))['results'] if h['session_id'] == s and 'opening' not in h]
def line(what, want, got): print('%-5s %-62s %s' % ('ok' if [k for k, _ in got] == want else 'LOOK', what, got), flush=True)
def spawned(rig, parent, before, other=None):
    rig = other or rig; return until(lambda: [r['sessionId'] for r in rig.bus('sessions.snapshots') if r['sessionId'] not in before], 40)
ids = lambda rig: {r['sessionId'] for r in rig.bus('sessions.snapshots')}
def spawn(parent, word, other=None, **more):
    old = ids(other or a); a.say(parent, 'CALL spawn_agent ' + json.dumps(dict({'provider': 'codex', 'cwd': (other or a).project, 'message': 'task%s please\nSAY done%s' % (word, word)}, **more)) + '\nSAY spawned' + word)
    new = spawned(a, parent, old, other); time.sleep(1); (other or a).settled(new[0]) if new else None; time.sleep(3); return new[0] if new else None
try:
    pair.start(); pair.known()
    p = a.launch('codex', 'parenta my own words\nSAY ready'); a.has(p, 'ready'); a.settled(p); line('a person starts a chat', ['user'], who(a, 'parenta', p))
    c = spawn(p, 'wombat'); line('a child\'s task', ['assistant'], who(a, 'taskwombat', c))
    a.say(c, 'ownquoll from me\nSAY yes'); a.has(c, 'yes'); a.settled(c); line('what a person says in it later', ['user'], who(a, 'ownquoll', c)); line('  the task, after that', ['assistant'], who(a, 'taskwombat', c))
    f = a.bus('launch.fork', {'sessionId': c})['sessionId']; a.settled(f); time.sleep(2); line('the task in a person\'s fork of it', ['assistant'], who(a, 'taskwombat', f)); line('  their own words in that fork', ['user'], who(a, 'ownquoll', f))
    a.kill(); a.start(); pair.linked(); line('the task after a kill', ['assistant'], who(a, 'taskwombat', c))
    a.end(c); a.launch('codex', 'afterresume mine\nSAY resumed', resume=c); a.has(c, 'resumed'); a.settled(c); line('the task after a resume with a message', ['assistant'], who(a, 'taskwombat', c)); line('  the message of the resume', ['user'], who(a, 'afterresume', c))
    c2 = spawn(p, 'bilby'); m = [i for i in a.items(c2) if i['kind'] == 'user_message'][0]
    print('revert', a.bus('sessions.revert', {'sessionId': c2, 'userMessageId': m.get('uuid') or m.get('message_id')})); time.sleep(1); a.say(c2, 'minekoala instead\nSAY okkoala'); a.has(c2, 'okkoala'); a.settled(c2); time.sleep(2)
    print('   chat now', [k + ': ' + str(t)[:20] for k, t in a.chat(c2)]); line('a person\'s first message after the task was taken back', ['user'], who(a, 'minekoala', c2)); time.sleep(12); line('  the same, indexed', ['user'], who(a, 'minekoala', c2))
    c3 = spawn(p, 'dingo', label='d', **{'message': ''}); print('child without a task:', c3)
    if c3: a.say(c3, 'minedingo first\nSAY okdingo'); a.has(c3, 'okdingo'); line('a person\'s first message in a child without a task', ['user'], who(a, 'minedingo', c3))
    j = a.bus('lookout.open', {}, timeout=200)['sessionId']; a.settled(j); cj = spawn(j, 'emu'); line('the task Juno gives', ['assistant'], who(a, 'taskemu', cj))
    t = a.launch('codex', 'You are taking over an in-progress session from another AI coding agent. First read the handoff brief at /x. Reply with a one-paragraph summary of the state and your next step.', continuesFrom=cj); a.settled(t); a.say(t, 'mineibis\nSAY okibis'); a.has(t, 'okibis'); time.sleep(2)
    line('a person\'s message in the chat that child was handed to', ['user'], who(a, 'mineibis', t)); line('  the takeover message', [], who(a, '"in-progress session"', t))
    r = spawn(p, 'gecko', b, hub='b'); print('on the linked machine', r)
    if r: line('the task of an agent on a linked machine, seen there', ['assistant'], who(b, 'taskgecko', r)); line('  seen from here', ['assistant'], who(a, 'taskgecko', r, linked=True))
    r = spawn(j, 'heron', b, hub='b'); print('Juno, on the linked machine', r)
    if r: line('the task Juno gives on a linked machine, seen there', ['assistant'], who(b, 'taskheron', r)); line('  seen from here', ['assistant'], who(a, 'taskheron', r, linked=True))
    for q in ('fleet', '"worker finished"', '"reports from agents"'): print('   ', q, [(h['kind'], h['snippet'][:60]) for h in a.bus('sessions.search', {'query': q})['results']])
finally: pair.close()
