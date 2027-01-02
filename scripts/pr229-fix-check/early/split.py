#!/usr/bin/env python3
"""How often Claude takes messages that waited for the end of a turn as more than one prompt, with nothing killed, and how far apart the terminal gets them.
   split.py <2|3> [tries=20] [free: without strace]     (the times: strace on Claude's own reads, where there is strace)"""
from lib import *
many = int(sys.argv[1]); part = '-'.join(sys.argv[2:]); tries = int(next((x for x in sys.argv[2:] if x.isdigit()), 20)); rig = ERig('split-%d-%s' % (many, part), retries=3); split = 0; gaps = []
def pid():
    for p in filter(str.isdigit, os.listdir('/proc')):
        try: a = open('/proc/%s/cmdline' % p, 'rb').read(); e = open('/proc/%s/environ' % p, 'rb').read()
        except OSError: continue
        if s.id.encode() in a and b'wks-shim' in a and ('HOME=' + rig.home).encode() in e: return int(p)
def asked():
    out = []
    for l in rig.last_rows(10 ** 6):
        r = json.loads(l)
        if r.get('type') == 'user' and not r.get('isMeta'): c = r['message']['content']; out.append(c if isinstance(c, str) else '\n'.join(p.get('text') or '' for p in c if isinstance(p, dict)))
        if r.get('type') == 'queue-operation' and r.get('operation') == 'enqueue': out.append('QUEUED ' + str(r.get('content')))
    return out
try:
    import shutil; rig.start(); s = S(rig, 'aa', 'pty').begin(); rig.watch(s.id); s.turn(check=False); time.sleep(1); trace = None
    if shutil.which('strace') and 'free' not in sys.argv: trace = subprocess.Popen(['strace', '-f', '-ttt', '-e', 'trace=write,writev', '-s', '60', '-p', str(pid()), '-o', rig.root + '/trace'], stderr=subprocess.DEVNULL); time.sleep(1)
    for n in range(tries):
        a0 = len(asked()); w, t = s.prompt(['WAIT 2']); rig.say(s.id, t); time.sleep(.8); ours = ['msg%02d%s' % (n, 'abc'[i]) for i in range(many)]; [rig.say(s.id, x) for x in ours]
        rig.has(s.id, 'said-' + w, 20); until(lambda: sum(x in ''.join(asked()[a0:]) for x in ours) == many, 15); rig.until_mode(20, 'input'); time.sleep(.7); got = [a for a in asked()[a0:] if 'msg' in a]; typed = [a for a in got if not a.startswith('QUEUED')]
        whole = sum(a.count(x) for a in typed for x in ours); split += len(typed) > 1; users = [str(x) for k, x in rig.chat(s.id) if 'user' in k]; shown = [sum(u.count(x) for u in users) for x in ours]
        ok = whole == many and shown == [1] * many; print('%-4s %2d: %d prompts %s; in the chat %s' % ('ok' if ok else 'FAIL', n, len(typed), got, shown), flush=True); ok or FAILS.append(str(n))
        if trace:
            time.sleep(.2); at = {}
            for l in open(rig.root + '/trace', errors='replace'):
                for x in ours:
                    if x in l and ('write(' in l or 'writev(' in l) and x not in at: at[x] = float(re.search(r'\d+\.\d+', l)[0])
            if len(at) == many: v = [at[x] for x in ours]; g = [round((b - a) * 1000, 1) for a, b in zip(v, v[1:])]; gaps += g; print('       ms between them as the shim writes them: %s' % g)
    print('   split in %d of %d; ms between two: %s' % (split, tries, sorted(gaps)))
finally:
    if 'trace' in globals() and trace: trace.terminate()
    finish(rig, 'split ' + ' '.join(sys.argv[1:]))
