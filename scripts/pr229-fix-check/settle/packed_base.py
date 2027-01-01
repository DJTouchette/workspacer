#!/usr/bin/env python3
"""A thread in three files (it went back twice), all of them packed by Codex, one of which cannot be read, or is gone, when
the chat is opened. Is nothing lost, and is the chat right once it is there?   packed_base.py <nth=1> [stream|pty] [gone|bad]"""
from settle_lib import *
nth = int((sys.argv[1:] or [1])[0]); t = (sys.argv[2:] or ['stream'])[0]; how = (sys.argv[3:] or ['gone'])[0]; r = CodyRig('packed-%d-%s-%s' % (nth, t, how))
def mid(q): return next(i.get('uuid') or i.get('message_id') for i in r.items(id) if i['kind'] == 'user_message' and re.search(r'Q%d ' % q, i['text']))
def turn(q): r.say(id, 'Q%d x\nTOOL echo m-%d\nSAY end-%d' % (q, q, q)); r.has(id, 'end-%d' % q, 40); r.settled(id); time.sleep(.6)
def back(q): r.bus('sessions.revert', {'sessionId': id, 'userMessageId': mid(q)}); time.sleep(1.2)
def qs(): return [re.match(r'Q\d+', x).group(0) for k, x in shape(r, id) if k == 'U' and re.match(r'Q\d', x)]
def agents_die():
    want = ('HOME=' + r.home).encode()
    for pid in filter(str.isdigit, os.listdir('/proc')):
        try:
            if want in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0') and int(pid) != r.fake.pid: os.kill(int(pid), 9)
        except OSError: pass
try:
    r.start(); id = r.launch('codex', 'Q1 x\nTOOL echo m-1\nSAY end-1', transport=t); r.has(id, 'end-1', 40); r.settled(id); time.sleep(.6)
    turn(2); turn(3); back(3); turn(4); turn(5); back(5); f = rollouts(r)
    r.say(id, 'Q6 x\nTOOL echo m-6\nSLOW 6\nSAY ' + ' '.join('v%d' % i for i in range(40)) + ' end-6'); r.has(id, 'v5 ', 40); r.kill(); time.sleep(8); agents_die()
    for x in f: subprocess.run(['node', '-e', 'const fs = require("fs"); fs.writeFileSync(process.argv[2], require("zlib").zstdCompressSync(fs.readFileSync(process.argv[1])))', x, x + '.zst'], check=True); os.rename(x, x.replace('rollout-', 'kept-') + '.kept')
    bad_ = f[nth] + '.zst'; data = open(bad_, 'rb').read(); os.remove(bad_)
    if how == 'bad': open(bad_, 'wb').write(data[:len(data) // 2])
    want = ['Q1', 'Q2', 'Q4', 'Q6']
    for n in range(3): r.start(); steady(r, id); now = qs(); check('file %d %s %s, opened %d: nothing is lost' % (nth, how, t, n), '' if [q for q in now if q in want] == want else '      has %s' % now); print(now); r.stop()
    open(bad_, 'wb').write(data); r.start(); steady(r, id); now = qs(); check('all there, packed', '' if now == want else '      has %s' % now); r.stop()
    for x in f: os.remove(x + '.zst'); os.rename(x.replace('rollout-', 'kept-') + '.kept', x)
    r.start(); had = steady(r, id); print(qs()); judge(r, id, had, 'all there, unpacked: as an import'); panics(r); print('%d bad' % len(bad))
finally: r.close()
