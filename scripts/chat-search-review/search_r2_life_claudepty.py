"""claude: continued outside, rewound outside or by Esc Esc, resumed, killed right after: what is found."""
from search_r2_life_lib import *
import base64
rig = Rig('r2life-claudepty')
def key(id, k, n=.6): rig.http('POST', '/sessions/%s/input' % id, {'bytes_b64': base64.b64encode(k.encode()).decode()}); time.sleep(n)
def uuid_of(f, w): return [r for r in map(json.loads, open(f)) if r.get('type') == 'assistant' and w in json.dumps(r)][-1]['uuid']
def state(name, id, want, gone): see(rig, name, [id], [(w, id) for w in want], [(w, id) for w in gone])
try:
    rig.start(); a = rig.launch('claude', 'askone\nSAY saidone ok', transport='pty'); rig.has(a, 'saidone', 40); rig.settled(a); turn(rig, a, 'two'); rig.end(a, 10); time.sleep(5.3)
    f = file_of(rig, 'claude', 'saidone'); outside(rig, 'claude', f, 'askthree\nSAY saidthree ok'); state('outside', a, ['saidone', 'saidtwo', 'saidthree'], [])
    time.sleep(5.2); outside(rig, 'claude', f, 'askfour\nSAY saidfour ok', '--resume-session-at', uuid_of(f, 'saidone')); state('rewound outside', a, ['saidone', 'saidfour'], ['saidtwo', 'saidthree', 'asktwo', 'askthree'])
    time.sleep(5.2); outside(rig, 'claude', f, 'askfive\nSAY saidfive ok'); rig.resume('claude', a); turn(rig, a, 'six'); G = ['saidtwo', 'saidthree']; state('resumed', a, ['saidone', 'saidfour', 'saidfive', 'saidsix'], G)
    rig.kill(); rig.start(); state('killed', a, ['saidone', 'saidfour', 'saidfive', 'saidsix'], G); rig.end(a, 10)
    # in the terminal: the user's own rewind of a chat that went on outside
    rig.launch('claude', None, resume=a, transport='pty'); time.sleep(4); rig.settled(a); print('   pty', rig.row(a).get('transport')); turn(rig, a, 'seven'); time.sleep(11)
    key(a, '\x1b', .3); key(a, '\x1b', 1.5)
    for k in ('\x1b[A', '\x1b[A', '\r', '\r'): key(a, k, 1.2)
    for _ in range(3): key(a, '\x15', .3)
    turn(a and rig, a, 'eight')
    rows = [json.loads(l) for l in open(f)]; by = {r['uuid']: r for r in rows if r.get('uuid')}; at = [r for r in rows if r.get('uuid') and r.get('type') == 'assistant'][-1]; line = ''
    while at: line += json.dumps(at.get('message')); at = by.get(at.get('parentUuid') or at.get('logicalParentUuid'))
    names = ['one', 'two', 'three', 'four', 'five', 'six', 'seven', 'eight']; W = ['said' + n for n in names if 'said' + n in line]; G = ['said' + n for n in names if 'said' + n not in line]; print('   truth by the file: there', W, 'gone', G, flush=True)
    state('rewound in the terminal', a, W, G); rig.kill(); rig.start(); state('killed', a, W, G); rig.end(a, 10); state('stopped', a, W, G)
    # words again that were taken back
    time.sleep(5.2); outside(rig, 'claude', f, 'asktwo\nSAY saidtwo ok'); W.append('saidtwo'); G.remove('saidtwo') if 'saidtwo' in G else None; state('said again outside', a, W, G); c = len(hits(rig, 'saidtwo', a)[0]); print('   saidtwo', c, 'times'); bad('saidtwo %d times' % c) if c != 2 else None
finally: over(rig)
