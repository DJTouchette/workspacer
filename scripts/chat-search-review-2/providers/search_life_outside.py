"""claude|codex: chats continued and taken back outside of Workspacer, and the first import."""
from search_life_lib import *
import sqlite3
p = sys.argv[1]; rig = Rig('out-' + p); ids = []
A = lambda w: 'apple' + w
P = lambda w: 'plum' + w
def msg(w): return '%s\nTHINK secret%s\nTOOL echo $((1000+5))-toolout\nSAY %s answered' % (P(w), w, A(w))
def phase(name, has, no=(), agent=None): see(rig, name, ids, [(f(w), i) for i, ws in has.items() for w in ws for f in (A, P)], [(f(w), i) for i, ws in dict(no).items() for w in ws for f in (A, P)] + [('1005-toolout', None)])
def theirs(id):
    f = [f for f in glob.glob(rig.home + ('/.claude/projects/**/*.jsonl' if p == 'claude' else '/.codex/sessions/**/*.jsonl'), recursive=True) if P(first[id]) in open(f).read() and '/subagents/' not in f]
    return f[0]
def outside(id, w, *more):
    f = theirs(id); name = os.path.basename(f)[:-6]
    if p == 'claude':
        r = rig.outside(name, msg(w), *more)
        if r.returncode or A(w) not in open(f).read(): print('  outside said', r.stderr[-300:])
        return f
    c = ['codex', 'exec', '--dangerously-bypass-approvals-and-sandbox', 'resume', re.search(r'[0-9a-f]{8}-[0-9a-f-]{27}$', name).group(0), msg(w)]
    r = subprocess.run(c, env=rig.env(), cwd=rig.project, capture_output=True, text=True, timeout=60, stdin=subprocess.DEVNULL)
    if A(w) not in r.stdout: print('  outside said', r.stdout[-200:], r.stderr[-300:])
    return f
import re
first = {}
def begin(w):
    i = rig.launch(p, msg(w)); first[i] = w; rig.has(i, A(w), 40); rig.settled(i); ids.append(i); return i
try:
    rig.start(); a = begin('aa'); b = begin('bb'); c = begin('cc')
    rig.say(b, msg('bd')); rig.has(b, A('bd')); rig.settled(b); rig.say(b, msg('be')); rig.has(b, A('be')); rig.settled(b)
    for i in ids: rig.end(i, 10)
    time.sleep(1); has = {a: ['aa'], b: ['bb', 'bd', 'be'], c: ['cc']}; phase('stopped', has)
    time.sleep(5.5); outside(a, 'af'); has[a] += ['af']; phase('went on outside, engine up', has)
    rig.stop(); outside(a, 'ag'); outside(c, 'ch'); has[a] += ['ag']; has[c] += ['ch']; rig.start(); phase('went on outside, engine down', has)
    rig.launch(p, msg('ai'), resume=a); rig.has(a, A('ai'), 40); rig.settled(a); has[a] += ['ai']; phase('resumed after that', has)
    rig.end(a, 10); time.sleep(5.5); outside(a, 'aj'); has[a] += ['aj']; phase('outside once more', has)
    no = {}
    if p == 'claude':
        rows = [json.loads(l) for l in open(theirs(b))]
        at = [r for r in rows if r.get('type') == 'assistant' and A('bb') in json.dumps(r)][-1]['uuid']
        time.sleep(5.5); outside(b, 'bk', '--resume-session-at', at); has[b] = ['bb', 'bk']; no = {b: ['bd', 'be']}; phase('taken back outside', has, no)
        time.sleep(5.5); phase('taken back, again', has, no)
    rig.kill()
    for f in glob.glob(rig.root + '/data/chats.db*'): os.remove(f)
    rig.start(); phase('first import (no chats.db)', has, no); o.until_indexed(rig, 30); phase('imported and indexed', has, no)
    con = sqlite3.connect(rig.root + '/data/chats.db'); print('   imports', con.execute('select * from imports').fetchall())
    rig.stop(); rig.start(); phase('restarted', has, no)
    d = rig.http('POST', '/sessions/%s/forget' % c); print('   delete', d); ids.remove(c); has.pop(c); phase('one deleted', has, dict(no, **{c: ['cc', 'ch']}))
    rig.stop(); rig.start(); phase('deleted, restarted', has, dict(no, **{c: ['cc', 'ch']}))
finally: over(rig)
