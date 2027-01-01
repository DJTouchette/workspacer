#!/usr/bin/env python3
"""What a window shows while an answer streams and commands end beside it, with and without an engine that joins in
the middle: does the answer ever shrink, stand twice, lose its place or vanish? And what is there in the end?
   reader.py <stream|pty> <none|kill|update|twice> [runs=2] [megabytes of earlier conversation=0]"""
import sys
sys.argv, args = ['walk.py'], sys.argv[1:]
from walk import *
from interrupted_line import line
t, how, runs, mb = args[0], args[1], int((args[2:] or [2])[0]), int((args[3:] or [0])[0]); words = ' '.join('w%d' % i for i in range(80))
for run in range(runs):
    r = WalkRig('reader-%s-%s-%d' % (t, how, run), 'unique', ['upd'] if how == 'update' else []); j = rd = None
    try:
        r.start(); j = Judge(r); id = r.launch('codex', 'SAY one', transport=t); r.has(id, 'one'); r.settled(id); time.sleep(.5)
        for m in range(mb): r.say(id, 'SAY big-%d\n' % m + 'lorem ipsum ' * 80000); r.has(id, 'big-%d' % m, 60); r.settled(id); time.sleep(.3)
        rd = Reader(r, id); states = []; look = rd.look
        def watch():
            look(); items = joined(rd.items); a = [i for i in items if i['kind'] == 'assistant_text' and re.match(r'\s*w\d', i['text'])]
            after = [i['kind'] for i in items[items.index(a[0]) + 1:] if i not in a] if a else []
            states.append((time.time(), len(a), ' '.join(i['text'].strip() for i in a).split(), after))
        rd.look = watch; rd.start(); time.sleep(.5)
        began = time.time(); r.say(id, '\n'.join('CALL exec_command {"cmd": "sleep %.1f; echo m-%d", "yield_time_ms": 250}' % (x, i) for i, x in enumerate((5, 5.3, 6, 7, 8, 9, 11, 13))) + '\nSLOW 9\nSAY ' + words)
        while not any(s[1] for s in states) and time.time() < began + 40: time.sleep(.05)
        for _ in range({'none': 0, 'twice': 2}.get(how, 1)):
            time.sleep(2); r.stop() if how == 'update' else r.kill(); r.start()
        r.has(id, 'w79', 40); r.settled(id); time.sleep(6)
        seen, notes = [], []
        for when, n, w, after in states:
            if n > 1: notes.append('%.1f in %d pieces' % (when - began, n))
            if w != words.split()[:len(w)] and w[:-1] != words.split()[:len(w) - 1]: notes.append('%.1f not in order: %s..%s' % (when - began, ' '.join(w[:3]), ' '.join(w[-3:])))
            if seen and len(w) < len(seen[-1]): notes.append('%.1f shrinks from %d to %d words' % (when - began, len(seen[-1]), len(w)))
            if after: notes.append('%.1f behind it: %s' % (when - began, after))
            seen.append(w)
        chat, got, want = flat(whole(r, id)), flat(rd.items), flat(j.says(id))
        why = '' if chat == want else Walk.show(None, chat, want)
        if got != chat: why += '\n      the reader has:\n' + Walk.show(None, got, chat, 'chat', 'reader')
        check('reader %s %s %d MB run %d: the end is right' % (t, how, mb, run), why)
        print('      in the end:', line(whole(r, id))[-330:]); out = []
        for x in notes:
            k = x.split(' ', 1)
            if out and out[-1][1] == k[1]: out[-1][2] = k[0]
            else: out.append([k[0], k[1], k[0]])
        for a, x, b in out[:14]: print('      saw %s to %s s: %s' % (a, b, x))
        for x in rd.seen[:8]: print('      ' + x[:200])
    finally:
        if rd: rd.over = True
        if j: j.close()
        r.close()
    shutil.rmtree(r.root, ignore_errors=True); shutil.rmtree(j.root, ignore_errors=True)
