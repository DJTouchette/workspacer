#!/usr/bin/env python3
"""After /clear Claude goes on in a new file. Is what is said there as safe as
before: an answer cut by kill -9, a resume, an import from the files?
   pr3_clear.py [stream|pty]"""
import glob, sys
from agents_lib import *
transport = (sys.argv[1:] or ['stream'])[0]
rig = AgentsRig('pr3-clear-' + transport + '-' + os.path.basename(BIN)); WORDS = ' '.join('w%d' % n for n in range(1, 41))


def show(when, id, *want):
    text = json.dumps(rig.chat(id)); miss = [w for w in want if w not in text]
    print('%-4s %-26s without %s | %s' % ('FAIL' if miss else 'ok', when, miss, [str(t)[:22].replace('\n', '/') for _, t in rig.chat(id)]), flush=True)


try:
    rig.start(); id = rig.launch('claude', 'SAY before-emu', transport=transport); rig.has(id, 'before-emu'); rig.settled(id)
    say = lambda t, w: (rig.say(id, t + '\nSAY ' + w), rig.has(id, w, 30), rig.settled(id, 20))
    say('q', 'before-two'); rig.say(id, '/clear'); time.sleep(4); rig.settled(id, 10); say('q', 'after-emu')
    for f in glob.glob(rig.home + '/.claude/projects/*/*.jsonl'): print('    ', os.path.basename(f), [w for w in ('before-emu', 'after-emu') if w in open(f).read()])
    print('     the row says', os.path.basename(str(rig.row(id).get('transcript_path')))); all = ['before-emu', 'before-two', 'after-emu']
    show('running', id, *all)
    rig.say(id, 'SLOW 10\nSAY ' + WORDS); time.sleep(5); rig.kill(); time.sleep(7); rig.start(); time.sleep(3)
    print('     mode', rig.row(id).get('mode')); show('cut, ended while away', id, *all, WORDS)
    rig.restart(); time.sleep(2); show('a second restart', id, *all, WORDS)
    rig.end(id); time.sleep(1); show('stopped', id, *all, WORDS)
    n = len(rig.requests()); rig.launch('claude', 'SAY resumed-emu', resume=id, transport=transport); print('     resumed', rig.has(id, 'resumed-emu', 30))
    sent = [r for r in rig.requests(n) if r['answer'].get('text') == 'resumed-emu']; heard = json.dumps(sent[-1]['turns']) if sent else ''
    print('     the agent remembers', [w for w in ('before-emu', 'after-emu', 'w39') if w in heard]); show('resumed', id, *all, WORDS, 'resumed-emu')
    rig.settled(id); rig.end(id); rig.stop()
    for f in glob.glob(rig.root + '/data/chats.db*'): os.remove(f)
    rig.start(); show('imported', id, *all, WORDS, 'resumed-emu')
finally: rig.close()
