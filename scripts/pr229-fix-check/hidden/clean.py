#!/usr/bin/env python3
"""Ends what cut-off runs of these scripts left: processes whose HOME is a root
of this tester's. clean.py [<part of a root's name>]; not while a run goes on."""
import os, sys, signal
n = 0
for pid in filter(str.isdigit, os.listdir('/proc')):
    try: env = open('/proc/%s/environ' % pid, 'rb').read().split(b'\0')
    except OSError: continue
    for v in env:
        v = v.decode(errors='replace')
        if v.startswith('HOME=/home/user/rev/roots/') and any(x in v for x in ('/h-', '/hidden/', '/strays', '/folder', '/own-', '/given-', '/ways-', '/hidden-rule/')) and (sys.argv[1:] or [''])[0] in v: os.kill(int(pid), signal.SIGKILL); n += 1; break
print('ended', n)
