"""How long a search inside one chat takes.  find.py BIN HOME"""
import sys,os,time,statistics
from bench import Engine,db
home=sys.argv[2]; e=Engine(sys.argv[1],home); c=db(home)
chats=c.execute("SELECT c.session_id,COUNT(*) n,SUM(length(body)) FROM chats c JOIN items i ON i.chat=c.rowid WHERE agent_id='' GROUP BY 1 ORDER BY n DESC").fetchall()
for sid,n,b in [chats[0],chats[1],chats[3],chats[20]]:
    for q in ('needle','zzqxv','session store'):
        ms=[]
        for _ in range(4):
            t=time.time(); s,r=e.get('/sessions/%s/find?q=%s'%(sid,q.replace(' ','%20'))); ms.append((time.time()-t)*1000)
        print(n,'items',b//1000,'KB',q,round(statistics.median(ms)),'ms',s,{k:(len(v) if isinstance(v,list) else v) for k,v in r.items()} if isinstance(r,dict) else r)
e.stop()
