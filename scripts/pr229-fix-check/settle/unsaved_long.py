#!/usr/bin/env python3
"""chats.db cannot be used (a folder stands in its place), and a Codex chat is longer than an engine holds (5000
items). The engine is killed while Codex works and joins it again. What does the chat end in once the turn is over?
   unsaved_long.py [turns=1000]   (6 items each; the file is made from a real one of a turn)"""
from settle_lib import *
import shutil
N = int((sys.argv[1:] or [1000])[0]); r = CodyRig('unsaved-%d' % N)
def grow():
    f = rollouts(r)[0]; lines = open(f).read().splitlines(); at = next(i for i, l in enumerate(lines) if '"task_started"' in l)
    body = lines[at:]; turn_id = json.loads(body[0])['payload']['turn_id']; whole_, out = '\n'.join(body), lines[:]
    found = set(re.findall(r'(?:msg|call|fc|fco|rs|resp)_[0-9a-f_-]{8,}', whole_)) | {m for m in re.findall(r'"(?:client_id|id)":"([0-9a-f-]{36})"', whole_)}
    body = [l for l in body if '"role":"developer"' not in l and 'environment_context' not in l]
    text = re.sub(r'You are running inside.*?(?=Q1 m-1)', '', '\n'.join(body), flags=re.S)
    for n in range(2, N + 1):
        t = text.replace(turn_id, '%s%08d' % (turn_id[:-8], n))
        for x in found: t = t.replace(x, (x[:-9] + '%01x%08d' % (int(x[-9], 16), n) if len(x) == 36 else x + '_%d' % n))
        out.append(re.sub(r'm-1\b', 'm-%d' % n, t).replace('Q1 m', 'Q%d m' % n).replace('end-1', 'end-%d' % n))
    out = [re.sub(r'"ordinal":\d+', lambda m: '"ordinal":%d' % i, l) for i, l in enumerate('\n'.join(out).split('\n'))]
    for x in glob.glob(r.home + '/.codex/thread_history_1.sqlite*') + glob.glob(r.home + '/.codex/turn_metadata_1.sqlite*'): os.remove(x)
    open(f, 'w').write('\n'.join(out) + '\n')
def end_of(when, want):
    got = [(k, t[:12]) for k, t in shape(r, id)]; q = [i for i in got if i[0] == 'U']
    return check('%s: the chat ends in this turn' % when, '' if any(want in i[1] for i in q[-1:]) else '      %d items, its last messages are %s' % (len(got), q[-2:]))
try:
    r.start(); id = r.launch('codex', 'Q1 m-1\nTOOL echo m-1-a\nTOOL echo m-1-b\nSAY m-1 end-1', transport='stream'); r.has(id, 'end-1', 40); r.settled(id); r.end(id); time.sleep(1); r.stop(); grow()
    for f in glob.glob(r.root + '/data/chats.db*'): os.remove(f)
    os.makedirs(r.root + '/data/chats.db/x'); r.start(); r.launch('codex', None, resume=id, transport='stream'); r.settled(id, 60); time.sleep(3)
    r.say(id, 'Q9999 z\nTOOL echo m-9999\nSLOW 9\nSAY ' + ' '.join('v%d' % i for i in range(40)) + ' end-9999'); r.has(id, 'v5 ', 60); end_of('before the kill', 'Q9999')
    r.restart(); r.has(id, 'v9 ', 15); end_of('joined', 'Q9999'); time.sleep(9); r.settled(id, 30); time.sleep(1); end_of('turn over', 'Q9999')
    said = [t for k, t in of_chat(r, id) if k == 'A']; check('the answer is there', '' if any('end-9999' in t for t in said) else '      the last is %r' % said[-1:]); print('%d bad' % len(bad))
finally: r.close()
