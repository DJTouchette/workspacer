#!/usr/bin/env python3
"""The chat of a stopped session whose thread goes on outside (`codex exec resume`) with a model that calls everything
call_0: is what was done there imported?   same_outside.py [same|turn|unique]"""
from cody_lib import *
ids = (sys.argv[1:] or ['same'])[0]; r = CodyRig('sameout-' + ids, ids)
def look(when):
    end = time.time() + 5
    while True:
        why, _, left = compare(r, id)
        if not why or time.time() > end: break
        time.sleep(.5)
    check('%s %s' % (ids, when), why)
try:
    r.start(); id = r.launch('codex', 'Q1 a\nTOOL echo m-1\nSAY end-1'); r.has(id, 'end-1', 40); r.settled(id)
    r.say(id, 'Q2 b\nTOOL echo m-2\nTOOL echo m-22\nSAY end-2'); r.has(id, 'end-2'); r.settled(id); r.end(id); time.sleep(1); look('stopped')
    r.restart(); look('started, read')
    thread = re.search(r'-([0-9a-f-]{36})\.jsonl', rollouts(r)[0]).group(1)
    for n in (3, 4):
        p = subprocess.run(['codex', 'exec', 'resume', thread, '--yolo', 'Q%d c\nTOOL echo m-%d\nTOOL echo m-%d%d\nSAY end-%d' % (n, n, n, n, n)], env=r.env(), cwd=r.project, capture_output=True, text=True, timeout=90, stdin=subprocess.DEVNULL); print('    outside:', p.returncode, p.stdout[-20:].strip())
        look('after a turn outside')
    r.launch('codex', 'Q5 d\nTOOL echo m-5\nSAY end-5', resume=id); r.has(id, 'end-5'); r.settled(id); look('resumed, a turn'); r.anew(); look('imported anew'); print('%d bad' % len(bad))
finally: r.close()
