#!/usr/bin/env python3
"""OpenCode alone, without Workspacer: four `opencode serve` started at once in a new home. Does each one stay?"""
from cody_lib import *
r = CodyRig('ocrace')
try:
    ps = [subprocess.Popen([CLIS + '/opencode', 'serve', '--port', str(free())], env=r.env(), cwd=r.project, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True) for _ in range(4)]
    time.sleep(25); print([p.poll() for p in ps])
    for p in ps:
        if p.poll() is not None: print(p.stdout.read()[-600:])
finally: r.close()
