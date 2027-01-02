import re,glob,os
L='/home/user/rev/logs/others8/tri/'
for p in ['codex','claude','pi-rpc','copilot','antigravity','opencode']:
  for r in '12':
    for v in ('p8','p7','c27'):
      f=L+'%s-%s-%s.log'%(v,p,r)
      if not os.path.exists(f): continue
      s=open(f).read(); g=lambda x:(re.search(x,s) or [None]*9)
      a=re.search(r'([\d.]+) s, engine cpu ([\d.]+) s \((\d+)%\), rss (\d+) MB, peak (\d+)',s)
      if not a: print(p,r,v,'-'); continue
      w=re.search(r'sessions +(\d+) asked, half in ([\d.]+) s, 95% in ([\d.]+), longest ([\d.]+)',s); b=re.search(r"'ready': (\d+), 'read': (\d+), 'delta': (\d+).*'slow': ([\d.]+)",s); l=re.search(r'live: (\d+) kB',s); send=re.search(r'send took at most ([\d.]+)',s); ld=re.search(r'load before ([\d.]+)',s)
      print('%-11s r%s %-3s load %5s  took %6s cpu %6s peak %s MB | n %4s half %s 95%% %s max %s send %s | bus ready %s delta %s slow %s | live %s kB | %s'%(p,r,v,ld and ld[1],a[1],a[2],a[5],*(w.groups() if w else '????'),send and send[1],*( (b[1],b[3],b[4][:4]) if b else '---'),l and l[1],'' if 'all held' in s else re.findall('^FAIL.*',s,re.M)[:2]))
