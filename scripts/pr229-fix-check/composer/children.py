#!/usr/bin/env python3
"""The status file while only background subagents (or a shell) work: in a terminal, and headless.   children.py terminal|headless agent|shell"""
from term import *
import queue
where, kind = sys.argv[1:3]
ask = {'agent': 'CALL Agent ' + json.dumps({'description': 'a child', 'prompt': 'WAIT 15\nSAY said-child', 'subagent_type': 'general-purpose', 'run_in_background': True}), 'foreground': 'CALL Agent ' + json.dumps({'description': 'a child', 'prompt': 'WAIT 15\nSAY said-child', 'subagent_type': 'general-purpose'}), 'shell': 'CALL Bash ' + json.dumps({'command': 'sleep 15', 'description': 'x', 'run_in_background': True})}[kind] + '\nSAY said-parent'
t = T('children-%s-%s' % (where, kind)); t0 = time.time(); p = None
def note(what): print('   %5.1f %s' % (time.time() - t0, what), flush=True)
states = {}
def rec():
    while not t.over:
        for f in glob.glob(t.home + '/.claude/sessions/*.json'):
            try: v = json.load(open(f))
            except (OSError, ValueError): continue
            s = (v.get('status'), v.get('kind'), v.get('entrypoint'))
            if states.get(f) != s: states[f] = s; note('%s %s' % (os.path.basename(f), s))
        time.sleep(.01)
try:
    threading.Thread(target=rec, daemon=True).start(); time.sleep(.5)
    if where == 'terminal': t.send(ask)
    else:
        env = dict({k: v for k, v in t.env().items() if not k.startswith(('CCR', 'AWS', 'CLOUDSDK', 'GIT_'))})
        p = subprocess.Popen(['/home/user/rev/cli/node_modules/.bin/claude', '-p', '--input-format', 'stream-json', '--output-format', 'stream-json', '--verbose', '--dangerously-skip-permissions'], env=env, cwd=t.project, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        def out():
            for l in p.stdout:
                try: m = json.loads(l)
                except ValueError: continue
                note('out: %s %s %s' % (m.get('type'), m.get('subtype') or '', str(m.get('result') or '')[:40]))
        threading.Thread(target=out, daemon=True).start(); note('headless is pid %d' % p.pid); p.stdin.write(json.dumps({'type': 'user', 'message': {'role': 'user', 'content': ask}}) + '\n'); p.stdin.flush()
    last = None; end = time.time() + 32
    while time.time() < end:
        if where == 'terminal':
            l = [x for x in t.lines() if x.startswith('●')][-1:]
            if l != last: last = l; note('screen: %s' % l)
        time.sleep(.1)
finally:
    if p: p.kill()
    t.close()
