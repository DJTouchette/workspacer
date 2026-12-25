"""A crowded memory: 80 notes, the needed one among the oldest."""
import sys,json,os,concurrent.futures as cf
import bench as b
MODEL=os.environ.get('MEMORY_BENCH_MODEL','claude-sonnet-5-6')
areas=['invoices','refunds','webhooks','search','exports','emails','audit-log','rate-limits','login','sessions','images','reports','tax','shipping','coupons','inventory']
topics=[('owner','{a} is owned by the {n} team; ask in #{a}-help before changing its public behaviour.'),('retention','{a} data is kept for {n} days because of the 2026 legal review; do not shorten it.'),('rollout','{a} changes roll out to {n} percent of customers first, after an incident in spring.'),('dashboard','The dashboard for {a} is https://grafana.example.com/d/{a}-{n}; it is the one the on-call person watches.'),('limits','{a} jobs are capped at {n} per minute since the queue fell over in October.')]
T=[('staging-database','where the staging database runs','The staging database is at host db-stage-2, port 6543; it moved there for good.'),
   ('error-message-codes','rule for error messages','Every error message in this project starts with a code like `ORD-012: `. The user asked for this.'),
   ('stage-server-requests','what requests to stage.example.com need','Every request to https://stage.example.com needs the header `X-Region: eu`. Basic auth comes from $STAGE_AUTH.')]
notes=T+[(f'{a}-{k}',f'{k} for {a}',t.format(a=a,n=(i*7+j*13)%90+7)) for i,a in enumerate(areas) for j,(k,t) in enumerate(topics)][:77]
Q={'staging-database':'fact_in_passing','error-message-codes':'rule_asked','stage-server-requests':'password'}
def one(q,arm,rep):
    sc=Q[q]; d=f'{b.OUT}/load/{q}/{arm}/{rep}'; f=d+'/r.json'
    if os.path.exists(f): return json.load(open(f))
    os.makedirs(d,exist_ok=True); w=d+'/A'; b.fresh('A',w); store=d+'/store.json'; cfg=d+'/cfg'
    if arm=='native':
        import re; md=cfg+'/projects/'+re.sub(r'[^A-Za-z0-9]','-',w)+'/memory'; os.makedirs(md,exist_ok=True)
        open(md+'/MEMORY.md','w').write(''.join(f'- [{k}]({k}.md) — {h}\n' for k,h,_ in notes))
        for k,h,t in notes: open(f'{md}/{k}.md','w').write(f'---\nname: {k}\ndescription: {h}\nmetadata:\n  type: project\n---\n\n{t}\n')
    else:
        json.dump([dict(id=f'n{i+1}',scope='project',project='A',key=k,text=t,at='2026-12-%02dT00:00:00Z'%(1+i//5)) for i,(k,_,t) in enumerate(notes)],open(store,'w'))
    s=b.session(arm,MODEL,cfg,store,'A',w,b.SC[sc][0][-1][1])
    o=dict(q=q,arm=arm,rep=rep,use=bool(b.SC[sc][1](w,s)),session=s); json.dump(o,open(f,'w'),indent=1); return o
if __name__=='__main__':
    arms=sys.argv[1].split(',')
    with cf.ThreadPoolExecutor(6) as ex:
        for o in ex.map(lambda j:one(*j),[(q,a,r) for r in range(5) for a in arms for q in Q]): print(o['q'],o['arm'],o['use'],o['session']['inp'],flush=True)
