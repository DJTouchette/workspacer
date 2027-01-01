#!/usr/bin/env python3
"""How long OpenCode is at full CPU on first use of a fresh config folder, and
whether the engine survives kills once that is over.   store_busy.py"""
from rig import *
r=Rig('store-busy')
def srv():
    for p in filter(str.isdigit, os.listdir('/proc')):
        try:
            if ('HOME='+r.home).encode() in open('/proc/%s/environ'%p,'rb').read() and b'opencode serve' in open('/proc/%s/cmdline'%p,'rb').read().replace(b'\0',b' ') and 'opencode' in os.readlink('/proc/%s/exe'%p): return p
        except OSError: pass
def cpu(p): return sum(map(int,open('/proc/%s/stat'%p).read().rsplit(')',1)[1].split()[11:13]))
def mid(tag,t):
    r.say(id,'SLOW 4\nSAY '+' '.join('w%d-%d'%(t,n) for n in range(1,161))); r.has(id,'w%d-159'%t,40); r.kill(); time.sleep(1); b=time.time()
    try: r.start(); print(tag,'up after %.1f'%(time.time()-b),r.row(id).get('mode'),r.has(id,'w%d-160'%t,30),flush=True); return True
    except Exception as e: print(tag,'NOT UP',str(e)[-45:].strip(),flush=True)
try:
    r.start(); id=r.launch('opencode','SAY hi-kiwi'); b=time.time(); r.has(id,'hi-kiwi',60); p=srv(); last=cpu(p); quiet=0; line=[]
    while time.time()-b<200 and quiet<25:
        time.sleep(2); c=cpu(p); line.append((round(time.time()-b),(c-last)//2)); quiet=quiet+1 if c-last<20 and time.time()-b>20 else 0; last=c
    print('cpu% per 2s:',line)
    os.system("ls %s/home/.config/opencode %s/home/.config/opencode/node_modules; du -sh %s/home/.config/opencode"%((r.root,)*3))
    for t in (1,2,3):
        if not mid('after it is quiet, kill %d'%t,t): break
finally: r.close()
