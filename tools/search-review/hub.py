#!/usr/bin/env python3
"""`workspacer search` through a real hub and its own engine.
hub.py WORKSPACER_BINARY HOME      HOME is changed."""
import json, os, re, subprocess, sys, time
from concurrent.futures import ThreadPoolExecutor
from bench import spread
from faults import say

binary, home = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
env = {k: v for k, v in os.environ.items() if not k.startswith(('CLAUDE', 'ANTHROPIC', 'CODEX', 'HUB_'))}
env.update(HOME=home, PATH='/usr/bin:/bin', WORKSPACER_USAGE_POLL_ON_BOOT='0', WKS_CLAUDE_BIN='/nonexistent/claude', XDG_RUNTIME_DIR=home + '/run')
os.makedirs(home + '/run', exist_ok=True)
at = ['--config-dir', home + '/config', '--hub-port', '17895']
out = open(home + '/hub.log', 'wb')
t0 = time.time()
hub = subprocess.Popen([binary, 'serve', *at, '--claudemon-api-port', '17891', '--claudemon-hook-port', '17890', '--no-mcp',
                        '--claudemon-db-path', home + '/data/state.db'], env=env, cwd=home, stdout=out, stderr=out)


def cli(*args):
    t = time.time()
    r = subprocess.run([binary, *args, *at], env=env, cwd=home, capture_output=True, text=True, timeout=60)
    return (time.time() - t) * 1000, r


try:
    while cli('status')[1].returncode:
        if hub.poll() is not None or time.time() - t0 > 60:
            raise SystemExit('no hub: ' + open(home + '/hub.log').read()[-3000:] + cli('status')[1].stderr)
        time.sleep(.1)
    say(ready_s=round(time.time() - t0, 1))
    ms, r = cli('search', '--json', 'needle3')
    say(first_ms=round(ms), code=r.returncode, out=r.stdout[:700], err=r.stderr[:300])
    say(status_alone=spread([cli('status')[0] for _ in range(10)]))
    for q in ('needle700', 'session', 'chat store index', 'nosuchwordanywhere', 'th'):
        runs = [cli('search', '--json', q) for _ in range(10)]
        say(q=q, codes=sorted({r.returncode for _, r in runs}), bytes=len(runs[0][1].stdout), **spread([ms for ms, _ in runs]))
    with ThreadPoolExecutor(8) as pool:
        runs = list(pool.map(lambda i: cli('search', '--json', 'session store %d' % i), range(40)))
    say(at_once=8, codes=sorted({r.returncode for _, r in runs}), **spread([ms for ms, _ in runs]))
    status = open('/proc/%d/status' % hub.pid).read()
    say(hub_rss_mb=int(re.search(r'VmRSS:\s+(\d+)', status)[1]) // 1024)
finally:
    hub.terminate()
    hub.wait(20)
