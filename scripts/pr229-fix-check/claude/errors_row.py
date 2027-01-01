#!/usr/bin/env python3
"""Several errors in one turn: one message starts a background subagent for each code of <codes>, and the answer to each
one's report fails with that code. Between them and at the end things happen. The chat has to have the errors of Claude's
file, each once and in order: while it runs, stopped, resumed, and as an import.
   errors_row.py stream|pty <codes, as 400,400,403> [<what after each, as kill,-,restart>] [<at the end, as branch,say,compact,clear,killdead,resume>]"""
from clib_here import *
T, codes = sys.argv[1], sys.argv[2].split(','); between = (sys.argv[3:] or ['-'])[0].split(','); last = [x for x in (sys.argv[4:] or [''])[0].split(',') if x]; H = os.path.dirname(os.path.abspath(__file__))
rig = CRig('row-%s-%s' % ('-'.join(a.replace(',', '_') for a in sys.argv[1:]), BUILD))
src = '''plain_mix = decide
CODES = %r
def decide(body, path):
    h = turns(body, path); last = h[-1][1] if h else ''
    behind = last.rsplit('</task-notification>', 1)[-1]
    if h and h[-1][0] == 'user' and '<task-notification>' in last and 'create a detailed summary' not in last and not re.search(r'(?m)^(SAY|FAIL) ', behind):
        k = re.findall(r'kid(\\d)', last); return dict(text='', slow=0, think='', fail=CODES[int(k[-1])])
    f = re.search(r'(?m)^FAIL (\\d+)\\s*\\Z', behind)
    return dict(text='', slow=0, think='', fail=int(f[1])) if f else plain_mix(body, path)


Server(('127.0.0.1', port), Model).serve_forever()
''' % [int(c) for c in codes]
model = open(H + '/mix_model.py').read(); open(rig.root + '/model.py', 'w').write(model[:model.rindex('Server((')] + src); rig.fake = subprocess.Popen(['python3', rig.root + '/model.py', str(rig.model), rig.log])
kid = lambda n: ['Agent', {'description': 'kid%d' % n, 'prompt': 'TOOL sleep %d\nSAY kid%d' % (2 + 6 * n, n), 'subagent_type': 'general-purpose', 'run_in_background': True}]
CODE = re.compile(r'fake refusal (\d+)')
def errs(): return [c for k, t in rig.chat(id) if 'API Error' in str(t) for c in CODE.findall(str(t))]
def infile():
    out = {}
    for f in glob.glob(rig.home + '/.claude/projects/*/*.jsonl'):
        for l in open(f):
            if '"isApiErrorMessage":true' in l: m = json.loads(l); out[m['uuid']] = (m['timestamp'], CODE.findall(l)[0])
    return [c for _, c in sorted(out.values())]
def dead():
    for p in filter(str.isdigit, os.listdir('/proc')):
        try:
            if id.encode() in open('/proc/%s/cmdline' % p, 'rb').read() and ('HOME=' + rig.home).encode() in open('/proc/%s/environ' % p, 'rb').read(): os.kill(int(p), 9)
        except OSError: pass
def look(when, wait=5): until(lambda: errs() == infile(), wait); say_(errs() == infile(), when, 'chat %s, files %s' % (errs(), infile()))
def words_(): return [w for k, t in rig.chat(id) for w in words(k, str(t))]
N = 1
def say(resume=False):
    global N
    N += 1; w = 'aa-%02dx' % N; t = 'ask-%s\nSAY said-%s' % (w, w); rig.launch('claude', t, resume=id, transport=T) if resume else rig.say(id, t); ok = rig.has(id, 'said-' + w, 30); rig.settled(id); ok or say_(False, 'answer ' + w, rig.chat(id)[-3:])
try:
    rig.start(); id = rig.launch('claude', 'ask-aa-01x\nSAY said-aa-01x', transport=T); rig.has(id, 'said-aa-01x'); rig.settled(id)
    rig.say(id, 'two\nPAR %s\nSAY said-two' % json.dumps([kid(n) for n in range(len(codes))])); rig.has(id, 'said-two', 20)
    for n in range(len(codes)):
        until(lambda: len(infile()) > n, 20, .1); how = between[n] if n < len(between) else '-'
        if how in ('kill', 'restart'): rig.restart(hard=how == 'kill')
        look('error %d, then %s' % (n + 1, how))
    for how in last:
        rig.settled(id, 10); time.sleep(.5)
        was = set(rig.files())
        if how == 'branch': rig.say(id, '/branch'); until(lambda: set(rig.files()) - was, 10); time.sleep(2)
        elif how == 'clear': rig.say(id, '/clear'); time.sleep(3)
        elif how == 'compact': rig.say(id, '/compact'); until(lambda: any(k == 'compaction' for k, _ in rig.chat(id)), 15); rig.settled(id)
        elif how == 'say': say()
        elif how == 'fail': n = len(infile()); rig.say(id, 'FAIL 400'); until(lambda: len(infile()) > n, 10)
        elif how == 'kill': rig.restart(); time.sleep(1.5)
        elif how == 'killdead': rig.kill(); dead(); rig.start(); time.sleep(1.5)
        elif how == 'end': rig.end(id); time.sleep(1)
        elif how == 'resume': say(True)
        look('after ' + how)
    if rig.row(id).get('mode') != 'stopped': rig.end(id)
    time.sleep(1); look('stopped'); say(True); look('resumed'); rig.end(id); rig.restart(hard=False); look('restarted'); rig.stop(); rig.drop_chats(); rig.start(); look('imported')
finally: done(rig)
