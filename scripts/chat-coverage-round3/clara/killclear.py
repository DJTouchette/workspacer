#!/usr/bin/env python3
"""kill -9 of the engine right before, in and after a /clear, in the first
answer after it, with the agent alive or dead (killed, or its machine gone)
when the next engine starts. Then the chat must have what the session's own
files have, once, and a resume must go on in the last of them.
killclear.py stream|pty [rounds] [first] [only]"""
from clib import *
t = sys.argv[1]; rounds = int((sys.argv[2:] or ['12'])[0]); first = int((sys.argv[3:] or ['0'])[0]); only = (sys.argv[4:] or [None])[0]; R = random.Random(first + 1)
rig = CRig('clara-killclear%d-%s-%s' % (first, t, BUILD)); dirs = ['%s/w%d' % (rig.root, n) for n in range(rounds)]
[os.makedirs(d) for d in dirs]; conf = rig.home + '/.claude.json'; v = json.load(open(conf)); v['projects'].update({d: {'hasTrustDialogAccepted': True} for d in dirs}); json.dump(v, open(conf, 'w'))


def mine(s):
    """The words of the session's folder, file by file, oldest first."""
    fs = glob.glob(rig.home + '/.claude/projects/*-' + os.path.basename(s.cwd) + '/*.jsonl')
    began = lambda f: next((m['timestamp'] for m in map(json.loads, open(f)) if m.get('timestamp')), 'z')
    return [(os.path.basename(f)[:-6], told(f)) for f in sorted(fs, key=began)]


def agents(s):
    for p in filter(str.isdigit, os.listdir('/proc')):
        try: a = open('/proc/%s/cmdline' % p, 'rb').read()
        except OSError: continue
        if s.id.encode() in a and (b'claude' in a or b'wks-shim' in a) and p != str(os.getpid()): yield int(p)


try:
    rig.start()
    for n, d in enumerate(dirs):
        kind = only or R.choice(['behind a /clear', 'in the first answer', 'queued behind a turn', 'before']); dead = 'dead' in sys.argv or R.choice([True, True, False]); gap = R.choice([0, .03, .1, .2, .35, .5, .8])
        s = S(rig, 'a%d' % n, t, cwd=d).begin(); s.turn(); rig.settled(s.id); time.sleep(.6)
        if kind == 'before': rig.kill(); rig.start(); rig.settled(s.id); time.sleep(.3); rig.say(s.id, '/clear'); time.sleep(gap)
        if kind == 'behind a /clear': rig.say(s.id, '/clear'); time.sleep(gap)
        if kind == 'in the first answer': s.clear(); w, p = s.prompt(['TOOL sleep 1', 'SLOW 1']); rig.say(s.id, p); time.sleep(.3 + gap * 3)
        if kind == 'queued behind a turn':
            w, p = s.prompt(['SLOW 2']); rig.say(s.id, p); time.sleep(.6); rig.say(s.id, '/clear'); v, p = s.prompt(); time.sleep(.1)
            if t == 'stream': rig.say(s.id, p)
            time.sleep(gap * 2)
        rig.kill(); time.sleep(R.choice([0, 1, 4]) if kind != 'queued behind a turn' else 4)
        if dead:
            for p in list(agents(s)):
                try: os.kill(p, 9)
                except OSError: pass
        rig.start(); time.sleep(1.5); rig.settled(s.id, 15); time.sleep(1); files = mine(s); want = [w for _, ws in files for w in ws]
        until(lambda: s.words() == want, 8); now = s.words(); what = 'round %d, %s + %.2f s, agent %s' % (n, kind, gap, 'dead' if dead else 'alive')
        ok = say_(now == want, '%s %s' % (t, what), 'chat %s, files %s, row %s' % (now, files, rig.rowdb(s.id)))
        last = files[-1]; s.mem = [None]
        if rig.row(s.id).get('mode') != 'stopped': s.end()
        until(lambda: s.words() == want, 4); w, p = s.prompt(); rig.launch('claude', p, resume=s.id, transport=t, cwd=d); came = rig.has(s.id, 'said-' + w, 30)
        sent = [r for r in rig.requests() if r['answer'].get('text') == 'said-' + w]; knew = [x for r, y in sent[-1]['turns'] for x in words(r, y)][:-1] if sent else None
        say_(came and [x for x in knew if x.startswith('ask')] == [x for x in last[1] if x.startswith('ask')], '   resumed in the last conversation', 'answered %s, knew %s, the last file has %s; files %s' % (came, knew, last, files))
        now = s.words(); want += ['ask-' + w, 'said-' + w]; say_(now == want, '   and the chat', 'chat %s, should %s' % (now, want)); rig.settled(s.id); s.end()
finally: done(rig)
