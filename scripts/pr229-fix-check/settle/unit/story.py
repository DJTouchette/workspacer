import sys,re,difflib
# story of one loud run: each BEGINS / SETTLED, with what changed, and want/has at the end
t=open(sys.argv[1],errors='replace').read(); only=sys.argv[2] if len(sys.argv)>2 else None
def norm(l): return re.sub(r'^(user|text|notice) \S+ ',r'\1 ',l.strip())[:70]
def diff(a,b):
    return [x for x in difflib.ndiff([norm(l) for l in a],[norm(l) for l in b]) if x[0] in '+-']
for m in re.finditer(r'^(BEGINS|SETTLED) (\S+) (.*?)\nbefore\n(.*?)after\n(.*?)(?:rollout\n(.*?))?\n(?=\S|$)',t+'\n.\n',re.S|re.M):
    k,key,rest,b,a,r=m.groups()
    if only and key!=only: continue
    b=[l for l in b.splitlines() if l.strip()]; a=[l for l in a.splitlines() if l.strip()]
    print(k,key,re.sub(r'/dev/shm\S*/','',rest)[:330],'rollout lines',len((r or '').splitlines()),'items',len(b),'->',len(a))
    for x in diff(b,a)[:14]: print('      ',x)
m=re.search(r'^has\n(.*?)^want\n(.*?)^file',t,re.S|re.M)
if m:
    print('END: + chat only, - missing'); 
    for x in diff([l for l in m.group(2).splitlines()],[l for l in m.group(1).splitlines()]): print('      ',x)
