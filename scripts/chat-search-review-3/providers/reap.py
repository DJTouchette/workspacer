"""Ends what a script of mine that was cut off left running: processes whose HOME (or arguments) are under roots/r3/providers/<name>. reap.py <name>..."""
import os, signal, sys
S = '/tmp/claude-0/s/685939380405/scratchpad/roots/r3/providers/'
for name in sys.argv[1:]:
    n = 0
    for pid in filter(str.isdigit, os.listdir('/proc')):
        if int(pid) in (os.getpid(), os.getppid()): continue
        try:
            e = open('/proc/%s/environ' % pid, 'rb').read(); c = open('/proc/%s/cmdline' % pid, 'rb').read()
            if (b'HOME=' + (S + name).encode() + b'/home') in e.split(b'\0') or (S + name + '/').encode() in c: os.kill(int(pid), signal.SIGKILL); n += 1
        except OSError: pass
    print(name, n)
