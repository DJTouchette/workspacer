#!/usr/bin/env python3
"""A thread goes back where no engine hears of it (chats.db is put back to how it was before, as if that had been in
another terminal), and Codex has packed its first rollout, which was not used for long. The chat is opened three times.
Does the turn that was taken back go?   packed_back.py [packed|plain|all] [stream|pty]"""
from settle_lib import *
import shutil
how = (sys.argv[1:] or ['packed'])[0]; t = (sys.argv[2:] or ['stream'])[0]; r = CodyRig('pback-%s-%s' % (how, t))
def mid(q): return next(i.get('uuid') or i.get('message_id') for i in r.items(id) if i['kind'] == 'user_message' and re.search(r'Q%d ' % q, i['text']))
def turn(q): r.say(id, 'Q%d x\nTOOL echo m-%d\nSAY end-%d' % (q, q, q)); r.has(id, 'end-%d' % q, 40); r.settled(id); time.sleep(.6)
def back(q): r.bus('sessions.revert', {'sessionId': id, 'userMessageId': mid(q)}); time.sleep(1.2)
def qs(): return [re.match(r'Q\d+', x).group(0) for k, x in shape(r, id) if k == 'U' and re.match(r'Q\d', x)]
def pack(x): subprocess.run(['node', '-e', 'const fs = require("fs"); fs.writeFileSync(process.argv[2], require("zlib").zstdCompressSync(fs.readFileSync(process.argv[1])))', x, x + '.zst'], check=True); os.remove(x)
try:
    r.start(); id = r.launch('codex', 'Q1 x\nTOOL echo m-1\nSAY end-1', transport=t); r.has(id, 'end-1', 40); r.settled(id); time.sleep(.6)
    turn(2); turn(3); back(3); turn(4); turn(5); r.end(id); time.sleep(1); r.restart(); steady(r, id); print('before', qs()); r.stop()
    kept = r.root + '/kept'; os.makedirs(kept); [shutil.copy(f, kept) for f in glob.glob(r.root + '/data/chats.db*')]
    r.start(); r.launch('codex', 'Q8 x\nSAY end-8', resume=id, transport=t); r.has(id, 'end-8', 40); r.settled(id); time.sleep(.6); back(5); turn(6); print('went back', qs()); r.end(id); time.sleep(1); r.stop()
    for f in glob.glob(r.root + '/data/chats.db*'): os.remove(f)
    for f in glob.glob(kept + '/*'): shutil.copy(f, r.root + '/data/')
    f = rollouts(r); print(len(f), 'files'); [pack(x) for x in (f if how == 'all' else f[:1] if how == 'packed' else [])]
    for n in range(3): r.start(); steady(r, id); now = qs(); print('opened', n, now); r.stop()
    check('%s %s: what was taken back is gone' % (how, t), '' if now == ['Q1', 'Q2', 'Q4', 'Q6'] else '      has %s' % now); r.start(); panics(r); print('%d bad' % len(bad))
finally: r.close()
