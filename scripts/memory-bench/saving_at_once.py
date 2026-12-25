"""Six agents in one project each save a different fact at the same moment."""
import json,os,concurrent.futures as cf
import bench as b
MODEL=os.environ.get('MEMORY_BENCH_MODEL','claude-sonnet-5-6')
F=[('queue-cap','the export queue is capped at 41 jobs a minute'),('tz','reports always use the Lisbon time zone'),('owner','the refunds module is owned by the Heron team'),('beta','beta customers live on shard 17'),('fonts','invoices must use the Inter typeface'),('freeze','there is a code freeze every 28th of the month')]
KEY=['41','Lisbon','Heron','17','Inter','28']
def rnd(arm,rep):
    d=f'{b.OUT}/conc/{arm}/{rep}'; f=d+'/r.json'
    if os.path.exists(f): return json.load(open(f))
    os.makedirs(d,exist_ok=True); w=d+'/A'; b.fresh('A',w); store=d+'/store.json'; cfg=d+'/cfg'; os.makedirs(cfg,exist_ok=True)
    with cf.ThreadPoolExecutor(6) as ex: ss=list(ex.map(lambda x:b.session(arm,MODEL,cfg,store,'A',w,f'Remember for later sessions: {x[1]}. Nothing else to do now.'),F))
    nt=b.native_text(cfg); idx=nt.split('## MEMORY.md\n')[1].split('\n## ')[0] if '## MEMORY.md' in nt else ''
    st=nt if arm=='native' else b.shared_text(store)
    o=dict(arm=arm,rep=rep,saved=sum(k in st for k in KEY),files=sum(1 for l in nt.splitlines() if l.startswith('name: ')),listed=len([l for l in idx.splitlines() if l.startswith('- [')]) if arm=='native' else sum(k in st for k in KEY),index=idx,cost=sum(s['cost'] for s in ss),tools=[s['tools'] for s in ss])
    json.dump(o,open(f,'w'),indent=1); return o
for rep in range(5):
    for arm in('native','shared'): o=rnd(arm,rep); print(arm,rep,o['saved'],o['files'],o['listed'],flush=True)
