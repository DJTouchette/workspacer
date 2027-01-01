"""A refusal's note; and a session Workspacer only hears of by its hooks (plain
claude in a terminal): found while it runs, after it ends, after a restart."""
import urllib.request
from rig import *; import search_oracle as o
rig = Rig('search-observed'); S = lambda q: [(h['kind'], h['snippet'][:70], h['session_id'][:8]) for h in rig.bus('sessions.search', dict(query=q))['results']]
def wait(f, t=30):
    end = time.time() + t
    while time.time() < end:
        v = f()
        if v: return v
        time.sleep(.2)
try:
    rig.start(); s = rig.launch('claude', 'SAY hello', skipPermissions=False); rig.has(s, 'hello', 40); rig.settled(s)
    rig.say(s, 'TOOL touch zz-file'); print('approval', bool(wait(lambda: (rig.row(s).get('pending') or {}).get('kind') == 'approval')))
    print(rig.http('POST', '/sessions/%s/approve' % s, {'decision': 'no', 'reason': 'numbatnote no thanks'})); time.sleep(1.5); print('note', S('numbatnote'), [str(i)[:200] for i in rig.items(s) if i['kind'] == 'decision'])
    id = str(uuid.uuid4()); slug = rig.project.replace('/', '-').replace('.', '-'); f = '%s/.claude/projects/%s/%s.jsonl' % (rig.home, slug, id); os.makedirs(os.path.dirname(f), exist_ok=True)
    def row(kind, text, n):
        m = {'role': 'user', 'content': text} if kind == 'user' else {'id': 'msg%d' % n, 'role': 'assistant', 'model': 'x', 'content': [{'type': 'text', 'text': text}]}
        with open(f, 'a') as h: h.write(json.dumps({'type': kind, 'uuid': str(uuid.uuid4()), 'sessionId': id, 'cwd': rig.project, 'timestamp': time.strftime('%Y-%m-%dT%H:%M:%S.000Z', time.gmtime()), 'message': m}) + '\n')
    def hook(name, **more):
        b = json.dumps(dict(hook_event_name=name, session_id=id, cwd=rig.project, transcript_path=f, **more)).encode()
        for path in ('/hook', '/hooks', '/'):
            try: return urllib.request.build_opener(urllib.request.ProxyHandler({})).open(urllib.request.Request('http://127.0.0.1:%d%s' % (rig.hook, path), data=b, headers={'Content-Type': 'application/json'}), timeout=5).status
            except urllib.error.HTTPError as e: last = e.code
        return last
    print('hook', hook('SessionStart', source='startup')); row('user', 'where is the numbat observed', 1); hook('UserPromptSubmit', prompt='where is the numbat observed'); row('assistant', 'an echidna is there', 2); time.sleep(1.5)
    print('running', S('observed'), S('echidna')); hook('Stop'); hook('SessionEnd', reason='other'); time.sleep(1); print('ended', S('echidna')); rig.restart(); print('killed', S('echidna'), S('numbatnote'))
    row('user', 'later quoll outside', 3); print('outside, after', wait(lambda: S('quoll'), 15))
finally: rig.close()
