import sys; sys.path.insert(0, str(__import__('pathlib').Path(__file__).resolve().parents[1]))
from wks import *
d=Display(int(os.environ.get("WKS_DISPLAY", 96))); a=App(d,local="v-states",scale=2); b=app_bus(a); time.sleep(1); w=a.home/"work"; S=f"{SHOTS}/"
def crop(n): a.shot(S+n+".png",(0,0,310,820))
def names(): return {r["sessionId"]:r["label"] for r in b.rows()}
try:
    ids=[b.spawn(w/f"p{i}",f"note {i}",f"Chat {c}") for i,c in enumerate("ABCDEF")]; time.sleep(4)
    a.click(275,114); crop("f0"); a.click(80,290,wait=2); crop("f1"); a.click(275,114)
    for i in ids: b.call("sessionSeen.mark",sessionId=i)
    time.sleep(1); crop("arch0"); at=(279.5,266)   # 2nd row's archive icon
    a.move(*at); time.sleep(.5); b.send(ids[0],"{work 20}"); time.sleep(1.5); crop("arch1"); a.click(*at,wait=2); crop("arch2")
    n=names(); print("archived:",[n.get(k,k) for k in b.call("sessionArchive.get")["archived"]])
    lo=min(ids); print("lowest id:",n[lo]); b.send(lo,"again"); time.sleep(2); print("unseen",[n.get(k) for k in b.call("sessionSeen.get")["unseen"]])
    a.quit(); a.start(); time.sleep(4); b=app_bus(a); crop("st"); print("unseen",[n.get(k) for k in b.call("sessionSeen.get")["unseen"]])
finally: a.quit(); d.stop()
