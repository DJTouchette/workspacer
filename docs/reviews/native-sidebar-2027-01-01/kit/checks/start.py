import sys; sys.path.insert(0, str(__import__('pathlib').Path(__file__).resolve().parents[1]))
from wks import *
d=Display(int(os.environ.get("WKS_DISPLAY", 96))); a=App(d,local="v-start",scale=1); b=app_bus(a); time.sleep(1); w=a.home/"work"
try:
    ids=[b.spawn(w/f"p{i}",f"note {i}",f"Chat {c}") for i,c in enumerate("ABCDEF")]; time.sleep(4)
    n={r["sessionId"]:r["label"] for r in b.rows()}; u=lambda b: sorted(n[k] for k in b.call("sessionSeen.get")["unseen"])
    print("lowest",n[min(ids)],"unseen before",u(b)); a.quit(); a.start(); time.sleep(4); print("unseen after start",u(app_bus(a)))
finally: a.quit(); d.stop()
