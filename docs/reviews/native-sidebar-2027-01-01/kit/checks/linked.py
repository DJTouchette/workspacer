import sys, os; sys.path.insert(0, str(__import__('pathlib').Path(__file__).resolve().parents[1]))
from wks import *
S=f"{SHOTS}/"; d=a=here=None; box=Hub("v-box")
def crop(n): a.shot(S+n+".png",(0,0,310,820)); return a.ocr((0,120,310,700))
def y(t): return a.find(t,(0,150,310,700))
try:
    here=Hub('v-here',peers=[{'name':'box','url':box.url,'token':box.token}]); d=Display(int(os.environ.get("WKS_DISPLAY", 96))); a=App(d,hub=here,scale=2); time.sleep(3)
    w=box.home/"work"; L=here.bus.spawn(here.home/"work/here","hi","Localdone"); F=box.bus.spawn(w/"there","hi","Remotedone"); time.sleep(.5)
    Q=box.bus.spawn(w/"there","{ask}","Remoteask"); time.sleep(6); crop("l0")
    p=y("Remotedone"); a.click(40,p[1],button=3,wait=1); a.shot(S+"lmenu.png",(0,0,420,820)); m=a.find("Pin",(60,300,400,820)); print("pin at",m); a.click(*m,wait=3); crop("l1")
    print("triage after Pin click:",here.bus.call("sessionTriage.get")["pinned"])
    here.bus.call("sessionTriage.pin",sessionId=f"hub:box/{F}"); time.sleep(2); crop("l2"); print("after bus pin:",here.bus.call("sessionTriage.get")["pinned"])
    print("unseen here:",here.bus.call("sessionSeen.get")["unseen"],"F",F)
    box.stop(); time.sleep(3); crop("l3"); a.key("Escape","ctrl+j",wait=2); a.shot(S+"l4.png")
    a.quit(); a.start(); time.sleep(3); crop("l5")
finally:
    for x,f in ((a,'quit'),(here,'stop'),(box,'stop'),(d,'stop')):
        try: x and getattr(x,f)()
        except Exception as e: print('cleanup',e)
