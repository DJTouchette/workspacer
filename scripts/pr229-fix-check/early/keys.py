#!/usr/bin/env python3
"""Which kinds of keys reach the fake model, and by what name the agents' own environment could tell of a sign-in. Names and kinds only."""
from lib import *
import collections
rig = ERig('keys')
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); rig.watch(s.id); s.turn(); time.sleep(1); out = rig.screen(200000); print('warning on the screen:', 'CCR_OAUTH_TOKEN_FILE' in out)
    for p in filter(str.isdigit, os.listdir('/proc')):
        try: env = open('/proc/%s/environ' % p, 'rb').read().split(b'\0'); a = open('/proc/%s/comm' % p).read().strip()
        except OSError: continue
        if ('HOME=' + rig.home).encode() in env: print(p, a, sorted(n for n in {e.split(b'=')[0].decode() for e in env} if n.startswith('CCR') or 'OAUTH' in n))
    print(collections.Counter(open(rig.log + '.keys').read().splitlines()))
finally: rig.close()
