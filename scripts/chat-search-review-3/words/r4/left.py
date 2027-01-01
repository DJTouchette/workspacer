"""A task taken back in a fork, then the child it came from deleted: is the task's text still in a file of the hub?   left.py"""
from linked_lib import *
rig = Machine('left'); W = 'zqs' + 'ecret'
def left(): return sorted({os.path.relpath(x, rig.root) for x in subprocess.run(['grep', '-rlaF', W, rig.root + '/data', rig.config, rig.home + '/.workspacer'], capture_output=True, text=True).stdout.split()})
ids = lambda: {r['sessionId'] for r in rig.bus('sessions.snapshots')}
try:
    rig.start(); p = rig.launch('codex', 'parent\nSAY ready'); rig.has(p, 'ready'); rig.settled(p); old = ids()
    rig.say(p, 'CALL spawn_agent ' + json.dumps({'provider': 'codex', 'cwd': rig.project, 'message': W + ' task\nSAY a'}) + '\nSAY did'); d = until(lambda: [i for i in ids() if i not in old], 40)[0]; until(lambda: any(i['kind'] == 'assistant_text' for i in rig.items(d)), 40); rig.settled(d)
    f = rig.bus('launch.fork', {'sessionId': d})['sessionId']; rig.settled(f); time.sleep(1); i = [i for i in rig.items(f) if i['kind'] == 'user_message'][0]; rig.bus('sessions.revert', {'sessionId': f, 'userMessageId': i.get('uuid') or i.get('message_id')}); rig.say(f, 'mine now\nSAY b'); rig.has(f, 'b'); rig.settled(f)
    for s in (d, p): rig.end(s); time.sleep(1); print('deleted', rig.bus('sessions.forget', {'sessionId': s})['ok'])
    time.sleep(8); print('fork\'s chat:', [str(t)[:30] for k, t in rig.chat(f)]); print('the deleted task is left in', left())
    for x in left():
        if x.endswith('.json'): print('   ', [l.strip()[:160] for l in open(rig.root + '/' + x).read().replace(',', ',\n').split('\n') if W in l])
    rig.restart(); time.sleep(5); print('after a restart', left())
finally: rig.close()
