#!/usr/bin/env python3
"""Many Codex (and OpenCode) sessions started at the same moment: each has a server of its own (its own listening
port) and only its own words; then the engine is killed and all are picked up, while new ones start; and again.
   crowd.py <codex> <opencode> [stream|pty] [rounds=2]     (COV_STANDIN=1: the repo's OpenCode stand-in)"""
from cody_lib import *
import threading
C, O, t, rounds = int(sys.argv[1]), int(sys.argv[2]), (sys.argv[3:] or ['stream'])[0], int((sys.argv[4:] or [2])[0])
r = CodyRig('crowd-%d-%d-%s' % (C, O, t)); said = {}; prov = {}; n = [0]
env = ('HOME=' + r.home).encode()
def one_bus(method, params):
    """A call on a connection of its own, so that many go at once."""
    ws = connect('ws://127.0.0.1:%d/bus' % r.port, additional_headers={'Authorization': 'Bearer ' + r.token}, max_size=None, open_timeout=20, proxy=None); ws.recv(timeout=20)
    ws.send(json.dumps({'op': 'call', 'id': 'x', 'method': method, 'params': params})); end = time.time() + 120
    try:
        while True:
            f = json.loads(ws.recv(timeout=max(.1, end - time.time())))
            if f.get('id') == 'x': return f.get('result') if f['op'] != 'error' else 'REFUSED ' + str(f.get('error'))
    finally: ws.close()
def start_one(p, q, out):
    text = 'Q%d x\nTOOL echo m-%d\nSAY end-%d' % (q, q, q)
    if p == 'codex': got = one_bus('launch.spawn', dict(provider='codex', cwd=r.project, skipPermissions=True, message=text, transport=t)); id = isinstance(got, dict) and got.get('sessionId')
    else:
        id = str(uuid.uuid4()); s, got = r.http('POST', '/sessions/spawn-managed', dict(provider=p, cwd=r.project, session_id=id, first_message=text.replace('\nTOOL echo m-%d' % q, ''), bin='%s/%s' % (r.root + '/bin' if rig_module.STANDIN else CLIS, p), yolo=True), timeout=120)
        if s >= 300: id = None
    out.append((p, q, id, got))
def launch(kinds):
    out, th = [], []
    for p in kinds: n[0] += 1; th.append(threading.Thread(target=start_one, args=(p, n[0], out)))
    [x.start() for x in th]; return out, th
def began(out, th):
    [x.join() for x in th]
    for p, q, id, got in out:
        if not id: check('%s %d was started' % (p, q), '      ' + str(got)[:300]); continue
        said[id] = [q]; prov[id] = p
def servers():
    """Who of this rig listens: {port: [what]}."""
    inode, out = {}, {}
    for l in open('/proc/net/tcp').read().splitlines()[1:]:
        f = l.split()
        if f[3] == '0A': inode[f[9]] = int(f[1].split(':')[1], 16)
    for pid in filter(str.isdigit, os.listdir('/proc')):
        try:
            if env not in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0'): continue
            c = open('/proc/%s/cmdline' % pid, 'rb').read().replace(b'\0', b' ').decode()
            for fd in os.listdir('/proc/%s/fd' % pid):
                l = os.readlink('/proc/%s/fd/%s' % (pid, fd))
                if l.startswith('socket:[') and l[8:-1] in inode: out.setdefault(inode[l[8:-1]], set()).add((pid, c[:150]))
        except OSError: pass
    return out
def look(when, wait=90):
    end, todo, why = time.time() + wait, dict(said), {}
    while todo and time.time() < end:
        for id in list(todo):
            got = [(k, int(re.search(r'Q(\d+) |end-(\d+)', x).group(1) or re.search(r'end-(\d+)', x).group(1))) for k, x in told(of_chat(r, id)) if k in 'UA' and re.search(r'Q\d+ |end-\d+', x)]
            want = [x for q in said[id] for x in (('U', q), ('A', q))]
            if got == want: del todo[id]; why.pop(id, None)
            else: why[id] = '      %s %s: want %s, has %s, mode %s, ends %s' % (prov[id], id[:8], want, got, r.row(id).get('mode'), str(r.chat(id)[-1:])[:300])
        time.sleep(.5)
    l = {p: v for p, v in servers().items() if any('app-server' in c or 'serve --' in c or 'agents.py' in c or 'opencode' in c for _, c in v) and not any('workspacer-rust' in c for _, c in v)}
    check('%s: %d sessions have their own words, after %.1f s' % (when, len(said), time.time() - end + wait), '\n'.join(why.values()))
    want = sum(1 for id in said if r.row(id).get('mode') not in ('stopped', None)); check('     as many ports that agents listen on as sessions', '' if len(l) == want else '      %d for %d: %s' % (len(l), want, sorted((p, [c[-70:] for _, c in v]) for p, v in l.items())))
    # Who asked the model what: never two sessions' words in one request.
    for q in r.requests():
        asked = {int(m) for role, x in q['turns'] for m in re.findall(r'Q(\d+) x', x)}
        if len(asked) > 1 and not any(asked <= set(v) for v in said.values()): check('a request with words of two sessions', '      %s' % asked); break
def all_say():
    th = []
    for id in said: n[0] += 1; said[id].append(n[0]); th.append(threading.Thread(target=one_bus, args=('sessions.sendMessage', {'sessionId': id, 'text': 'Q%d x\nSAY end-%d' % (n[0], n[0])})))
    [x.start() for x in th]; [x.join() for x in th]
try:
    r.start()
    if O and not rig_module.STANDIN:
        # OpenCode itself falls over when several start in a new home at once (opencode_race.py): one before the rest.
        began(*launch(['opencode'])); look('a first OpenCode', 240)
    began(*launch(['codex'] * C + ['opencode'] * O)); look('%d codex + %d opencode at once' % (C, O), 240); all_say(); look('each another message')
    for k in range(rounds):
        r.kill(); r.start(); two = launch(['codex'] * max(1, C // 3) + ['opencode'] * (O // 3)); began(*two); look('killed, up, %d new ones at that moment' % (max(1, C // 3) + O // 3), 120); all_say(); look('each another message')
    print('locks left: %s' % glob.glob('/tmp/wks-port-*.lock')[:5]); print('%d bad' % len(bad))
finally: r.close()
