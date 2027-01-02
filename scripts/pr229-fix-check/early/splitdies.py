#!/usr/bin/env python3
"""Messages that waited for the end of a turn, taken by Claude as more than one prompt, and Claude dies as soon as it wrote the first of them down: each is in the chat
once, and what Claude did not write down is told.   splitdies.py <2|3> [tries=10] [slow: strace on the shim, so that Claude splits them more often] [run]"""
from lib import *
many = int(sys.argv[1]); tries = int((sys.argv[2:] or ['10'])[0]); slow = 'slow' in sys.argv; rig = ERig('splitdies-' + '-'.join(sys.argv[1:]), retries=3); parted = 0; trace = None
def pid(shim=False):
    for p in filter(str.isdigit, os.listdir('/proc')):
        try: a = open('/proc/%s/cmdline' % p, 'rb').read(); e = open('/proc/%s/environ' % p, 'rb').read()
        except OSError: continue
        if s.id.encode() in a and (b'wks-shim' in a) == shim and b'strace' not in a and ('HOME=' + rig.home).encode() in e: return int(p)
def asked():
    out = []
    for l in rig.last_rows(10 ** 6):
        try: r = json.loads(l)
        except ValueError: continue
        if r.get('type') == 'user' and not r.get('isMeta'): c = r['message']['content']; out.append(c if isinstance(c, str) else '\n'.join(p.get('text') or '' for p in c if isinstance(p, dict)))
    return out
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); rig.watch(s.id); s.turn(check=False); time.sleep(1)
    for n in range(tries):
        if slow: trace = subprocess.Popen(['strace', '-f', '-e', 'trace=write,writev,read', '-p', str(pid(True)), '-o', '/dev/null'], stderr=subprocess.DEVNULL); time.sleep(.5)
        a0, c0, p = len(asked()), len(rig.chat(s.id)), pid(); w, t = s.prompt(['WAIT 2']); rig.say(s.id, t); time.sleep(.8); ours = ['msg%02d%s' % (n, 'abc'[i]) for i in range(many)]; [rig.say(s.id, x) for x in ours]
        until(lambda: any(ours[0] in a for a in asked()[a0:]), 20, .004); os.kill(p, 9); trace and (trace.terminate(), trace.wait()); time.sleep(9)
        took = ''.join(asked()[a0:]); new = rig.chat(s.id)[c0:]; users = [str(x) for k, x in new if 'user' in k]; notes = [str(x) for k, x in new if re.search(r'Claude (may not have got|did not get|stopped before)', str(x))]
        has = [x in took for x in ours]; shown = [sum(u.count(x) for u in users) for x in ours]; parted += not all(has); ok = shown == [1] * many and all(has) != bool(notes)
        print('%-4s %2d: Claude wrote down %s; in the chat %s; notices %s' % ('ok' if ok else 'FAIL', n, has, shown, notes), flush=True); ok or FAILS.append(str(n))
        w, t = s.prompt(); rig.launch('claude', t, resume=s.id, transport='pty'); rig.has(s.id, 'said-' + w, 30); rig.until_mode(20, 'input'); time.sleep(1)
    print('   Claude had not all of them at %d of %d deaths' % (parted, tries))
finally:
    if trace: trace.terminate()
    finish(rig, 'splitdies ' + ' '.join(sys.argv[1:]))
