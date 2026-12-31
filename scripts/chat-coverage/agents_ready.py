#!/usr/bin/env python3
"""Does `workspacer serve` come back after a kill while one agent does not
answer (it is stopped with SIGSTOP, as a hung or starved one)? The engine waits
up to 20 s for its agents to replay (claudemon daemon/mod.rs REATTACH_LIMIT),
and `serve` gives up after 20 s (hub-rs cli/serve.rs).  agents_ready.py [provider ...]"""
from agents_lib import *

table = Table('agents_ready')


def agents_of(rig):
    """The agents' own processes: this rig's, but not the hub's or its shims."""
    out = []
    for pid in filter(str.isdigit, os.listdir('/proc')):
        try:
            if ('HOME=' + rig.home).encode() not in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0'): continue
            line = open('/proc/%s/cmdline' % pid, 'rb').read().replace(b'\0', b' ').decode()
        except OSError: continue
        if 'workspacer-rust' not in line and 'wks-shim' not in line and line: out.append((int(pid), line))
    return out


for p in sys.argv[1:] or PROVIDERS:
    rig = AgentsRig('agents-ready-' + p); held = []
    try:
        rig.start()
        a, b = rig.launch(p, 'SAY hello-' + p), rig.launch('antigravity', 'SAY hello-other')
        rig.has(a, 'hello-' + p); rig.has(b, 'hello-other'); rig.settled(a); rig.settled(b)
        held = [pid for pid, line in agents_of(rig) if '/agy' not in line or p == 'antigravity']
        for pid in held: os.kill(pid, signal.SIGSTOP)
        rig.kill()
        def up():
            began = time.time()
            try: Rig.start(rig, wait=60)
            except RuntimeError as e: return False, 'after %.0f s: %s' % (time.time() - began, str(e).strip()[-200:])
            print('     up after %.1f s' % (time.time() - began)); return True
        table.check('serve starts though one agent hangs (%d processes held)' % len(held), p, 'restarted', up)
        for pid in held:
            try: os.kill(pid, signal.SIGCONT)
            except OSError: pass
        held = []
        if rig.serve.poll() is not None: AgentsRig.start(rig)
        time.sleep(3)
        table.check('  the other agent still runs', p, 'restarted', lambda: (rig.row(b).get('mode') == 'input', rig.row(b).get('mode')))
        table.check('  the agent itself still runs', p, 'restarted', lambda: (rig.row(a).get('mode') == 'input', rig.row(a).get('mode')))
    finally:
        for pid in held:
            try: os.kill(pid, signal.SIGCONT)
            except OSError: pass
        rig.close()
table.save(rig)
