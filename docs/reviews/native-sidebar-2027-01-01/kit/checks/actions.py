import sys; sys.path.insert(0, str(__import__('pathlib').Path(__file__).resolve().parents[1]))
from wks import *
d=Display(int(os.environ.get("WKS_DISPLAY", 96))); a=App(d,local="v-act",scale=2); b=app_bus(a); time.sleep(1); w=a.home/"work"; S=f"{SHOTS}/"; SB=(0,180,310,660)
try:
    f=b.spawn(w/"p","{fail}","Broken build"); time.sleep(.6); h=b.spawn(w/"p","{hang}","Busy worker"); time.sleep(.6); b.spawn(w/"p","hi","Anchor"); time.sleep(4)
    a.click(80,205,wait=1.5)
    y=a.find("Busy",SB)[1]; a.move(80,y); time.sleep(1); a.click(80,y,button=3); a.shot(S+"stopmenu.png"); a.click_text("Stop current",(80,0,420,820),wait=2)
    a.shot(S+"stop.png",(0,0,900,820)); print("Busy worker:",[r["mode"] for r in b.rows() if r["sessionId"]==h])
    y=a.find("Broken",SB)[1]; a.click(80,y,mods=["ctrl"],wait=2); a.shot(S+"split.png")
    a.resize(820,560); time.sleep(1); y=a.find("Anchor",(0,100,310,400)); print(y); a.move(80,y[1]); time.sleep(1); a.click(80,y[1],button=3,wait=1.5); a.shot(S+"menu820.png")
finally: a.quit(); d.stop()
