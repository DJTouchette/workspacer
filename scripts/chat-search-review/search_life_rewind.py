"""claude|codex: a rewind by Esc Esc in the terminal Workspacer runs, then one more message."""
from search_life_lib import *
import base64
p = sys.argv[1]; rig = Rig('rewind-' + p); ids = []
A = lambda w: 'apple' + w
def key(id, k, n=.6): rig.http('POST', '/sessions/%s/input' % id, {'bytes_b64': base64.b64encode(k.encode()).decode()}); time.sleep(n)
def turn(id, w): rig.say(id, 'plum%s\nSAY %s answered' % (w, A(w))); rig.has(id, A(w), 20) or print('   no answer', w); rig.settled(id); time.sleep(1)
try:
    rig.start(); a = rig.launch(p, 'plumaa\nSAY appleaa answered', transport='pty'); ids.append(a); rig.has(a, A('aa'), 40); rig.settled(a); time.sleep(1); turn(a, 'bb'); turn(a, 'cc')
    time.sleep(12)  # indexed
    key(a, '\x1b', .3); key(a, '\x1b', 1.5)
    for k in (['\x1b[A', '\x1b[A', '\r', '\r'] if p == 'claude' else ['\x1b[D', '\r']): key(a, k, 1.2)
    for _ in range(3): key(a, '\x15', .3)   # the old prompt is put back in the box
    turn(a, 'dd'); said = [str(t)[:14] for k, t in rig.chat(a) if k in ('user_message', 'assistant_text')]; print('   chat', said)
    want = [w for w in ('aa', 'bb', 'cc', 'dd') if any(A(w) in str(t) for _, t in rig.chat(a))]; gone = [w for w in ('aa', 'bb', 'cc') if w not in want]; print('   taken back', gone)
    for name, do in (('rewound', lambda: 0), ('killed', lambda: (rig.kill(), rig.start())), ('stopped', lambda: rig.end(a, 10)), ('restarted', lambda: (rig.stop(), rig.start()))):
        do(); see(rig, name, ids, [(A(w), a) for w in want], [(f + w, a) for w in gone for f in ('apple', 'plum')])
finally: over(rig)
