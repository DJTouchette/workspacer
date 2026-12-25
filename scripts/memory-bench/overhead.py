"""How many tokens each memory adds to a session that does nothing, empty and with 80 notes."""
import bench as b,os,json,shutil,concurrent.futures as cf
from crowded import MODEL,notes
def go(j):
    arm,full=j; d=f'{b.OUT}/ov/{arm}{full}'; shutil.rmtree(d,ignore_errors=True); os.makedirs(d); w=d+'/A'; b.fresh('A',w); store=d+'/s.json'; cfg=d+'/cfg'
    if full:
        import re
        if arm=='native':
            md=cfg+'/projects/'+re.sub(r'[^A-Za-z0-9]','-',w)+'/memory'; os.makedirs(md); open(md+'/MEMORY.md','w').write(''.join(f'- [{k}]({k}.md) — {h}\n' for k,h,_ in notes))
        else: json.dump([dict(id=f'n{i+1}',scope='project',project='A',key=k,text=t,at='2026-12-01T00:00:00Z') for i,(k,_,t) in enumerate(notes)],open(store,'w'))
    s=b.session(arm,MODEL,cfg,store,'A',w,'Reply with only: ok'); return j,s['inp']
with cf.ThreadPoolExecutor(6) as ex:
    for r in ex.map(go,[('none',0),('native',0),('shared',0),('native',1),('shared',1)]): print(r)
