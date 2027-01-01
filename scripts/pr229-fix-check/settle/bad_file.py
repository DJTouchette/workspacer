#!/usr/bin/env python3
"""The rollout of a Codex chat is bad for a moment as the chat is opened after the machine went off in a turn: half
written, empty, gone, full of zeros (`zeros_t`: with the time of the whole one), another thread's, in archived_sessions, packed. Does the chat keep every word it
had, and is it right once the file is? One chat for each.   bad_file.py [stream|pty] [turn|unique|same] [only,these]"""
from settle_lib import *
import shutil
t = (sys.argv[1:] or ['stream'])[0]; ids = (sys.argv[2:] or ['unique'])[0]; only = (sys.argv[3:] or [''])[0].split(',')
r = CodyRig('bad-%s-%s' % (t, ids), ids); kinds = ['cut25', 'cut60', 'cut90', 'empty', 'gone', 'zeros', 'zeros_t', 'other', 'archived', 'packed', 'dir', 'header']
kinds = [k for k in kinds if only == [''] or k in only]; chats = {}
def agents_die():
    want = ('HOME=' + r.home).encode()
    for pid in filter(str.isdigit, os.listdir('/proc')):
        try:
            if want in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0') and int(pid) != r.fake.pid: os.kill(int(pid), 9)
        except OSError: pass
def file_of(id): return rollouts(r, (r.thread(id).get('thread') or r.thread(id).get('thread_id')) if 0 else None)
def words(id): return [(k, x) for k, x in shape(r, id) if k in 'UCOA']
def spoil(kind, f):
    data = open(f, 'rb').read(); n = len(data)
    if kind.startswith('cut'): open(f, 'wb').write(data[:n * int(kind[3:]) // 100])
    elif kind == 'header': open(f, 'wb').write(data[:200])
    elif kind == 'empty': open(f, 'wb').close()
    elif kind == 'gone': os.remove(f)
    elif kind in ('zeros', 'zeros_t'): at = os.stat(f); open(f, 'wb').write(data[:n // 2] + bytes(n - n // 2)); kind == 'zeros_t' and os.utime(f, ns=(at.st_atime_ns, at.st_mtime_ns))
    elif kind == 'other': open(f, 'wb').write(open(next(c['file'] for k, c in chats.items() if k != kind), 'rb').read())
    elif kind == 'dir': os.remove(f); os.makedirs(f)
    elif kind == 'archived':
        to = f.replace('/sessions/', '/archived_sessions/'); os.makedirs(os.path.dirname(to), exist_ok=True); os.rename(f, to)
    elif kind == 'packed':
        subprocess.run(['node', '-e', 'const fs = require("fs"); fs.writeFileSync(process.argv[2], require("zlib").zstdCompressSync(fs.readFileSync(process.argv[1])))', f, f + '.zst'], check=True); os.remove(f)
    return data
def mend(kind, f, data):
    if kind == 'dir': shutil.rmtree(f)
    if kind == 'archived': os.remove(f.replace('/sessions/', '/archived_sessions/'))
    if kind == 'packed': os.path.exists(f + '.zst') and os.remove(f + '.zst')
    at = os.stat(f) if kind == 'zeros_t' else None; open(f, 'wb').write(data)
    if at: os.utime(f, ns=(at.st_atime_ns, at.st_mtime_ns))
try:
    r.start()
    for n, k in enumerate(kinds):
        a = 'a%d' % n; seen = set(rollouts(r)); id = r.launch('codex', 'Q1 %s\nTOOL echo m-%s-1\nSAY end-%s-1' % (a, a, a), transport=t); r.has(id, 'end-%s-1' % a, 40); r.settled(id)
        f = next(iter(set(rollouts(r)) - seen)); chats[k] = dict(id=id, file=f, a=a)
        for q in (2, 3): r.say(id, 'Q%d %s\nTOOL echo m-%s-%d\nSAY end-%s-%d' % (q, a, a, q, a, q)); r.has(id, 'end-%s-%d' % (a, q), 40); r.settled(id)
        r.say(id, 'Q4 %s\nTOOL echo m-%s-4\nSLOW 6\nSAY ' % (a, a) + ' '.join('v%d' % i for i in range(30)) + ' end-%s-4' % a); time.sleep(1.2)
    time.sleep(1); had = {k: words(c['id']) for k, c in chats.items()}; r.kill(); time.sleep(8); agents_die()
    for k, c in chats.items(): c['data'] = spoil(k, c['file'])
    r.start(); plain = lambda l: [(k, x.strip()) for k, x in l]
    for k, c in chats.items():
        steady(r, c['id']); c['bad'] = words(c['id']); lost = [x for x in had[k] if not any(y[0] == x[0] and y[1].startswith(x[1].strip()[:38]) for y in c['bad'])]; foreign = [x for x in c['bad'] if x[0] == 'U' and c['a'] not in x[1]]
        check('%s %s %s: opened while the file is so, nothing is lost' % (t, ids, k), '' if not lost and not foreign else '      lost %s, of another chat %s' % (lost, foreign))
    r.stop()
    for k, c in chats.items(): mend(k, c['file'], c['data'])
    r.start()
    for k, c in chats.items(): steady(r, c['id']); c['then'] = words(c['id'])
    panics(r); r.anew()
    for k, c in chats.items(): steady(r, c['id']); want = words(c['id']); check('%s %s %s: right once the file is' % (t, ids, k), '' if c['then'] == want else '      chat   %s\n      import %s' % (c['then'], want))
    print('%d bad' % len(bad))
finally: r.close()
