#!/usr/bin/env python3
"""A Claude session the user ran in a terminal of their own (Workspacer knows it from its hooks), deleted from History: still shown?   foreign.py"""
import re
from fordir3 import *
rig = Rig('foreign-%d' % os.getpid())
try:
    rig.start(); id = str(uuid.uuid4()); d = rig.home + '/.claude/projects/' + re.sub('[^a-zA-Z0-9]', '-', rig.project); os.makedirs(d, exist_ok=True); path = d + '/' + id + '.jsonl'
    now = time.strftime('%Y-%m-%dT%H:%M:%S.000Z', time.gmtime()); u, a = str(uuid.uuid4()), str(uuid.uuid4()); base = dict(isSidechain=False, timestamp=now, sessionId=id, cwd=rig.project, version='2.1.358')
    with open(path, 'w') as f:
        f.write(json.dumps({**base, 'parentUuid': None, 'type': 'user', 'uuid': u, 'message': {'role': 'user', 'content': 'firstpapaya by hand'}}) + '\n')
        f.write(json.dumps({**base, 'parentUuid': u, 'type': 'assistant', 'uuid': a, 'message': {'id': 'msg_1', 'type': 'message', 'role': 'assistant', 'model': 'claude-stand-in', 'content': [{'type': 'text', 'text': 'answered'}]}}) + '\n')
    def hook(name, **more):
        q = urllib.request.Request('http://127.0.0.1:%d/hook' % rig.hook, json.dumps(dict(hook_event_name=name, session_id=id, cwd=rig.project, transcript_path=path, **more)).encode(), {'content-type': 'application/json'})
        return urllib.request.build_opener(urllib.request.ProxyHandler({})).open(q, timeout=20).status
    print('hooks', hook('SessionStart', source='startup'), hook('UserPromptSubmit', prompt='firstpapaya by hand'), hook('Stop'), hook('SessionEnd', reason='exit')); time.sleep(5)
    print('before', sorted(shown(rig, id, 'firstpapaya'))); print('delete', t(lambda: rig.bus('sessions.forget', {'sessionId': id}))); time.sleep(1)
    print('after', json.dumps(shown(rig, id, 'firstpapaya'))[:900]); rig.stop(); rig.start(); time.sleep(4); print('next start', sorted(shown(rig, id, 'firstpapaya')))
finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
