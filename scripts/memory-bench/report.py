"""What the runs in MEMORY_BENCH_OUT (default: runs/) add up to."""
import collections,glob,json
import bench as b
ARMS=('none','native','shared','prepend','both')
def load(pattern): return [json.load(open(f)) for f in sorted(glob.glob(f'{b.OUT}/{pattern}/r.json'))]
R=[r for r in load('*/*/*/*') if 'model' in r]
for m in sorted({r['model'] for r in R}):
    M=[r for r in R if r['model']==m]; arms=[a for a in ARMS if any(r['arm']==a for r in M)]
    print(f'\n## {m}')
    for k,title in(('use','the later session got it right'),('save','the store holds what it should (and not what it should not)')):
        print(f'\n{title}\n  {"":18}',*[f'{a:>8}' for a in arms])
        for s in [s for s in b.SC if any(r['sc']==s for r in M)]+['total']:
            x=[[r[k] for r in M if r['arm']==a and s in(r['sc'],'total') and r[k] is not None] for a in arms]
            if any(x): print(f'  {s:18}',*[f'{sum(v)}/{len(v)}'.rjust(8) for v in x])
    print('\nper session')
    for a in arms:
        S=[s for r in M if r['arm']==a for s in r['sessions']]; av=lambda k:sum(s[k] for s in S)/len(S)
        print(f'  {a:8} n={len(S)} input {av("inp"):.0f} (not cached {av("fresh"):.0f}) output {av("out"):.0f} turns {av("turns"):.1f} cost ${av("cost"):.4f} seconds {av("secs"):.0f}')
g=collections.defaultdict(list)
for o in load('load/*/*/*'): g[o['arm']].append(o['use'])
if g: print('\n## 80 notes, the needed one among the oldest\n',*[f'{a} {sum(v)}/{len(v)}' for a,v in g.items()])
g=collections.defaultdict(list)
for o in load('conc/*/*'): g[o['arm']].append(o['listed'])
if g: print('\n## six sessions saving at once: notes a later session is shown\n',*[f'{a} {sum(v)}/{6*len(v)}' for a,v in g.items()])
