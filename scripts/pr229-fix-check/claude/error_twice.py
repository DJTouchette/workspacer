#!/usr/bin/env python3
"""A terminal: two subagents in the background, started by one message. The answer to each one's report fails (API error
400), with a clean restart of the engine in between, or after both. Claude's file has two errors after one message. Does
the chat?   error_twice.py [once] [stream] [branch]   branch: /branch after that (terminal); once: no restart in between; stream: in the app"""
from clib_here import *
once = 'once' in sys.argv; T = 'stream' if 'stream' in sys.argv else 'pty'; rig = CRig('errtwice-%s-%s-%s' % (T, once, BUILD)); H = os.path.dirname(os.path.abspath(__file__))
src = '''plain_mix = decide
def decide(body, path):
    h = turns(body, path); last = h[-1][1] if h else ''
    if '<task-notification>' in last or h and h[-1][0] == 'user' and 'task-notification' in last: return dict(text='', slow=0, think='', fail=400)
    return plain_mix(body, path)


Server(('127.0.0.1', port), Model).serve_forever()
'''
model = open(H + '/mix_model.py').read(); open(rig.root + '/model.py', 'w').write(model[:model.rindex('Server((')] + src); rig.fake = subprocess.Popen(['python3', rig.root + '/model.py', str(rig.model), rig.log])
kid = lambda n, s: ['Agent', {'description': 'kid%d' % n, 'prompt': 'TOOL sleep %d\nSAY kid%d' % (s, n), 'subagent_type': 'general-purpose', 'run_in_background': True}]
def see(): return [x for k, t in rig.chat(id) for x in (['E'] * str(t).count('API Error') if 'API Error' in str(t) else [{'user_message': 'U:', 'assistant_text': 'A:', 'tool_use': 'C:', 'tool_result': 'R:'}.get(k, k + ':') + ' '.join(str(t).split())[:20]])]
try:
    rig.start(); id = rig.launch('claude', 'one\nSAY said-one', transport=T); rig.has(id, 'said-one'); rig.settled(id)
    rig.say(id, 'two\nPAR %s\nSAY said-two' % json.dumps([kid(1, 2), kid(2, 14)])); rig.has(id, 'said-two', 20); print('asked', see(), flush=True)
    ok = until(lambda: 'E' in see(), 15); print('first ', ok, see(), flush=True)
    time.sleep(1)
    if not once: rig.restart(); time.sleep(1)
    until(lambda: see().count('E') > 1, 25); time.sleep(1); live = see(); print('live  ', live)
    f = glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % id)[0]; n = sum('"isApiErrorMessage":true' in l for l in open(f)); print('errors in the file', n, [t for k, t in rig.chat(id) if 'API Error' in str(t)])
    if 'branch' in sys.argv:
        was = set(rig.files()); rig.say(id, '/branch'); print('branched', bool(until(lambda: set(rig.files()) - was, 10))); time.sleep(3); live = see(); print('in the branch', live)
    say_(live.count('E') == n, 'the chat has %d errors' % n, live); rig.end(id); time.sleep(1); rig.restart(); say_(see().count('E') == n, 'stopped', see()); rig.stop(); rig.drop_chats(); rig.start(); time.sleep(.5); say_(see().count('E') == n, 'imported', see())
finally: done(rig)
