"""The start of a task an agent gave (agentTask) against the first message: forms of tasks, and a person's first message after all kinds
of ways; then what Delete from History leaves of it.   tasks4.py"""
from linked_lib import *
import sys
from juno_common import config
rig = Machine('tasks4', config=config(provider='codex'))
def who(q, s): return [(h['kind'], h['snippet'][:50]) for h in rig.bus('sessions.search', dict(query=q))['results'] if h['session_id'] == s]
def line(what, want, got): print('%-5s %-66s %s' % ('ok' if [k for k, _ in got] == want else 'LOOK', what, got), flush=True)
ids = lambda: {r['sessionId'] for r in rig.bus('sessions.snapshots')}
def spawn(parent, message, **more):
    old = ids(); n = len(rig.items(parent)); rig.say(parent, 'CALL spawn_agent ' + json.dumps(dict({'provider': 'codex', 'cwd': rig.project, 'message': message}, **more)) + '\nSAY didspawn'); new = until(lambda: [i for i in ids() if i not in old], 30)
    if not new: print('no child:', [str(i.get('content'))[:200] for i in rig.items(parent)[n:] if i['kind'] == 'tool_result']); return None
    until(lambda: any(i['kind'] == 'assistant_text' for i in rig.items(new[0])), 40); rig.settled(new[0]); time.sleep(2); return new[0]
def first(s): return [i for i in rig.items(s) if i['kind'] == 'user_message'][0]
def revert(s): i = first(s); rig.bus('sessions.revert', {'sessionId': s, 'userMessageId': i.get('uuid') or i.get('message_id')}); time.sleep(1)
def say(s, t, w): rig.say(s, t + '\nSAY ' + w); rig.has(s, w); rig.settled(s); time.sleep(1)
SCHEMA = {'type': 'object', 'properties': {'ok': {'type': 'boolean'}}}
try:
    rig.start(); p = rig.launch('codex', 'parent\nSAY ready'); rig.has(p, 'ready'); rig.settled(p)
    forms = {'short': 'zqshort\nSAY a', 'over 200 words': 'zqlong ' + 'word ' * 400 + '\nSAY a', 'over 200 characters in few words': 'zqchars ' + 'x' * 150 + ' ' + 'é' * 200 + '\nSAY a', 'crlf and blank lines': '\r\n\r\n  zqcrlf\r\n\r\n- two\r\nSAY a', 'with a result schema': 'zqschema\nSAY a'}
    for provider in ('codex', 'claude', 'copilot', 'acp'):
        for n, m in forms.items():
            s = spawn(p, m, provider=provider, **({'acpAgent': 'oc'} if provider == 'acp' else {}), **({'resultSchema': SCHEMA} if 'schema' in n else {})); s and line('%s: task, %s' % (provider, n), ['assistant'], who(m.split()[0], s))
    for t in ('pty',):
        for prov in ('claude', 'codex'):
            for n in ('short', 'with a result schema'): s = spawn(p, forms[n], provider=prov, transport=t, **({'resultSchema': SCHEMA} if 'schema' in n else {})); s and line('%s in a terminal: task, %s' % (prov, n), ['assistant'], who(forms[n].split()[0], s))
    c = spawn(p, 'zqkid do it\nSAY a'); say(c, 'zqmine one', 'b')
    f = rig.bus('launch.fork', {'sessionId': c})['sessionId']; rig.settled(f); time.sleep(2); line('fork: the task', ['assistant'], who('zqkid', f)); line('fork: the person\'s words', ['user'], who('zqmine', f))
    revert(f); say(f, 'zqforkfirst own', 'c'); line('fork, task taken back: the person\'s first message', ['user'], who('zqforkfirst', f))
    g = rig.bus('launch.fork', {'sessionId': f})['sessionId']; rig.settled(g); time.sleep(2); line('fork of that fork', ['user'], who('zqforkfirst', g))
    revert(c); say(c, 'zqkidfirst own', 'd'); line('task taken back: the person\'s first message', ['user'], who('zqkidfirst', c)); revert(c); say(c, 'zqkid do it', 'a'); line('  the same words as the task, typed by the person', ['user'], who('zqkid', c))
    LEADT = 'You are taking over an in-progress session from another AI coding agent. First read the handoff brief at /x. Reply with a one-paragraph summary of the state and your next step.'
    k = spawn(p, 'zqhand do it\nSAY a'); t = rig.launch('codex', LEADT + '\nzqover also do this\nSAY e', continuesFrom=k); rig.settled(t); time.sleep(3); line('child handed over, own words in that message', ['user'], who('zqover', t))
    t = rig.launch('codex', 'zqplainover only mine\nSAY e', continuesFrom=k); rig.settled(t); time.sleep(3); line('  with only own words', ['user'], who('zqplainover', t))
    rig.end(k); rig.launch('codex', 'zqres mine\nSAY r', resume=k); rig.has(k, 'r'); rig.settled(k); time.sleep(2); line('child resumed by the person', ['user'], who('zqres', k))
    n = spawn(p, ''); n and (say(n, 'zqnotask mine', 'h'), line('child without a task', ['user'], who('zqnotask', n)))
    j = rig.bus('lookout.open', {}, timeout=200)['sessionId']; rig.settled(j); x = spawn(j, 'zqjuno do it\nSAY a'); x and line('Juno\'s task', ['assistant'], who('zqjuno', x))
    rig.restart(); line('after a kill: Juno\'s task', ['assistant'], who('zqjuno', x)); line('  and the fork\'s first', ['user'], who('zqforkfirst', f))
    # what Delete leaves: in any file of the hub and engine (not the provider's own, nor the parents' calls)
    q = rig.launch('codex', 'parent2\nSAY ready'); rig.has(q, 'ready'); rig.settled(q)
    def left(w):
        out = subprocess.run(['grep', '-rlaF', w, rig.root + '/data', rig.config, rig.home + '/.workspacer'], capture_output=True, text=True).stdout.split(); return sorted({os.path.relpath(x, rig.root) for x in out})
    hide = 'zqd' + 'elete'; d = spawn(q, hide + ' do it\nSAY a'); e = rig.bus('launch.fork', {'sessionId': d})['sessionId']; rig.settled(e); time.sleep(2); print('before the delete:', left(hide)); 
    for s, what in ((d, 'child'), (e, 'its fork'), (q, 'the parent that wrote it')):
        rig.end(s); time.sleep(1)
        for m in ('sessions.forget',):
            try: r = rig.bus(m, {'sessionId': s}); print('deleted', what, m, str(r)[:150]); break
            except Exception as ex: last = str(ex)
        else: print('delete', what, last[:200])
        time.sleep(4); print('   left in', left(hide))
        if s == d: line('the fork of the deleted child: the task', ['assistant'], who(hide, e))
    rig.restart(); time.sleep(8); print('after a restart left in', left(hide)); rig.stop(); print('stopped, left in', left(hide))
finally: rig.close()
