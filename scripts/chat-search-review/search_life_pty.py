"""claude|codex in a terminal: /clear, /compact, a rewind by keys; killed, stopped; and a session that is used in a second terminal while Workspacer runs it."""
from search_life_lib import *
p = sys.argv[1]; rig = Rig('pty-' + p); ids = []
A = lambda w: 'apple' + w
P = lambda w: 'plum' + w
def msg(w): return '%s SAY\nSAY %s answered' % (P(w), A(w))
def turn(id, w): rig.say(id, msg(w)); rig.has(id, A(w), 20) or print('   no answer', w, rig.chat(id)[-2:]); rig.settled(id); time.sleep(1)
def phase(name, has, no=()): see(rig, name, ids, [(f(w), i) for i, ws in has.items() for w in ws for f in (A, P)], [(f(w), i) for i, ws in dict(no).items() for w in ws for f in (A, P)])
def keys(id, *ks):
    for k in ks: print('   key', repr(k), rig.http('POST', '/sessions/%s/input' % id, {'bytes_b64': __import__('base64').b64encode(k.encode()).decode()})) if 0 else send(id, k); time.sleep(1)
def send(id, k): 
    r = rig.http('POST', '/sessions/%s/input' % id, {'text': k, 'raw': True, 'submit': False}); 
    if r[0] >= 300: print('   key', repr(k), r)
try:
    rig.start(); a = rig.launch(p, msg('aa'), transport='pty'); ids.append(a); rig.has(a, A('aa'), 40); rig.settled(a); turn(a, 'bb'); turn(a, 'cc')
    has = {a: ['aa', 'bb', 'cc']}; phase('terminal', has)
    rig.say(a, '/compact'); time.sleep(5); rig.settled(a); phase('compacted', has); turn(a, 'dd'); has[a] += ['dd']; phase('after', has)
    if p == 'claude': rig.say(a, '/clear'); time.sleep(3); turn(a, 'ee'); has[a] += ['ee']; phase('/clear', has)
    rig.kill(); rig.start(); phase('killed', has); turn(a, 'ff'); has[a] += ['ff']; phase('went on', has)
    rig.end(a, 10); phase('stopped', has); rig.stop(); rig.start(); phase('restarted', has)
    b = rig.launch(p, msg('ga')); ids.append(b); rig.has(b, A('ga'), 40); rig.settled(b); has[b] = ['ga']; time.sleep(1)
    fs = [f for f in glob.glob(rig.home + ('/.claude/projects/**/*.jsonl' if p == 'claude' else '/.codex/sessions/**/*.jsonl'), recursive=True) if P('ga') in open(f).read()]; n = fs[0][:-6]
    c = ['claude', '--dangerously-skip-permissions', '--resume', os.path.basename(n), '-p', msg('gb')] if p == 'claude' else ['codex', 'exec', '--dangerously-bypass-approvals-and-sandbox', 'resume', re.search(r'[0-9a-f]{8}-[0-9a-f-]{27}$', n).group(0), msg('gb')]
    r = subprocess.run(c, env=rig.env(), cwd=rig.project, capture_output=True, text=True, timeout=60, stdin=subprocess.DEVNULL); print('   second terminal', r.stdout[-60:].strip(), r.stderr[-200:] if r.returncode else '')
    time.sleep(6); h, inc = find(rig, A('gb')); print('   while ours runs: found', len(h), 'incomplete', inc, 'chat has it', any(A('gb') in str(t) for _, t in rig.chat(b)))
    rig.end(b, 10); time.sleep(6); has[b] += ['gb']; phase('ours stopped', has)
finally: over(rig)
