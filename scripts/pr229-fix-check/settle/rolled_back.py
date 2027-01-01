#!/usr/bin/env python3
"""A Codex from before 0.155 (COV_CLIS: a node_modules/.bin with e.g. @openai/codex@0.149.0), which writes a turn that
was taken back as `thread_rolled_back` into the same file. The last turn of a stopped session is taken back outside of
Workspacer (over Codex's own app-server, as its terminal and the IDE do), and another message said. Is the turn that
was taken back gone from the chat?   rolled_back.py [turns=2] [said|unsaid]   (`unsaid`: nothing is said after it)"""
from settle_lib import *
n = int((sys.argv[1:] or [2])[0]); more = (sys.argv[2:] or ['said'])[0]; r = CodyRig('rb-%d-%s' % (n, more))
def outside(thread, text):
    p = subprocess.Popen([CLIS + '/codex', 'app-server'], cwd=r.project, env=r.env(), stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    def send(id, method, params): p.stdin.write(json.dumps({'id': id, 'method': method, 'params': params}) + '\n'); p.stdin.flush()
    def until(ok):
        for l in p.stdout:
            m = json.loads(l)
            if ok(m): return m
    send(1, 'initialize', {'clientInfo': {'name': 'x', 'version': '1'}, 'capabilities': {'experimentalApi': True}}); until(lambda m: m.get('id') == 1); p.stdin.write('{"method":"initialized"}\n')
    send(2, 'thread/resume', {'threadId': thread}); print('resume', str(until(lambda m: m.get('id') == 2))[:80])
    send(3, 'thread/rollback', {'threadId': thread, 'numTurns': 1}); print('rollback', str(until(lambda m: m.get('id') == 3))[:160])
    if text: send(4, 'turn/start', {'threadId': thread, 'input': [{'type': 'text', 'text': text}]}); print('turn', str(until(lambda m: m.get('method') == 'turn/completed'))[:120])
    time.sleep(.5); p.terminate(); p.wait()
try:
    r.start(); id = r.launch('codex', 'Q1 a\nTOOL echo m-1\nSAY end-1', transport='stream'); r.has(id, 'end-1', 40); r.settled(id); time.sleep(.5)
    for i in range(2, n + 1): r.say(id, 'Q%d b\nTOOL echo m-%d\nSAY end-%d' % (i, i, i)); r.has(id, 'end-%d' % i, 40); r.settled(id); time.sleep(.5)
    print('before', shape(r, id)); r.end(id); time.sleep(1); f = rollouts(r)[-1]; print('codex', rows(f)[0]['payload'].get('cli_version'))
    outside(rows(f)[0]['payload']['id'], 'Q9 z\nTOOL echo m-9\nSAY end-9' if more == 'said' else None); print('marks', [x['payload'] for x in rows(f) if x['payload'].get('type') == 'thread_rolled_back'], len(rollouts(r)), 'file(s)')
    had = steady(r, id); judge(r, id, had, 'the last of %d turns taken back outside, %s: chat = import' % (n, more)); panics(r); print('%d bad' % len(bad))
finally: r.close()
