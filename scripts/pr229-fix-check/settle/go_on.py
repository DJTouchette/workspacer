#!/usr/bin/env python3
"""A model that counts its calls from call_0 in every turn, and a user who says `go on` again and again. The last
turn in Workspacer had one `go on` sent into it when the engine was killed; Codex ended it, and went too; the next
`go on` is said with `codex exec resume` outside. Then the chat is opened.   go_on.py <stream|pty> [go|other]
`other`: the message outside says something else."""
from settle_lib import *
t, what = sys.argv[1], (sys.argv[2:] or ['go'])[0]; r = CodyRig('goon-%s-%s' % (t, what))
def agents_die():
    want = ('HOME=' + r.home).encode()
    for pid in filter(str.isdigit, os.listdir('/proc')):
        try:
            if want in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0') and int(pid) != r.fake.pid: os.kill(int(pid), 9)
        except OSError: pass
def start_fake(): r.fake = subprocess.Popen(['python3', MINE + '/go_on_model.py', str(r.model), r.log]); time.sleep(.4)
try:
    start_fake(); r.start(); id = r.launch('codex', 'Q1 a\nTOOL echo m-1\nSAY end-1', transport=t); r.has(id, 'end-1', 40); r.settled(id); time.sleep(.5)
    r.say(id, 'Q2 b\nTOOL sleep 4; echo m-2\nSAY end-2'); time.sleep(2.5); r.say(id, 'go on'); r.has(id, 'v3 ', 40); time.sleep(1)
    print('before', shape(r, id)); r.kill()
    while 'task_complete' not in open(rollouts(r)[-1]).read().splitlines()[-1]: time.sleep(.3)   # Codex ends the turn alone
    time.sleep(.5); agents_die(); thread = rows(rollouts(r)[-1])[0]['payload']['id']
    x = subprocess.run([CLIS + '/codex', 'exec', 'resume', '--skip-git-repo-check', '--dangerously-bypass-approvals-and-sandbox', thread, 'go on' if what == 'go' else 'Q3 c\nTOOL echo m-3-a\nTOOL echo m-3-b\nSAY end-3'], cwd=r.project, env=r.env(), capture_output=True, text=True, timeout=60, stdin=subprocess.DEVNULL)
    print('outside', x.returncode, x.stdout[-60:], x.stderr[-200:] if x.returncode else '')
    r.start(); r.settled(id, 10); had = steady(r, id, 12); raw = r.items(id)
    judge(r, id, had, '%s %s: chat = import' % (t, what)); panics(r); print('%d bad' % len(bad))
finally: r.close()
