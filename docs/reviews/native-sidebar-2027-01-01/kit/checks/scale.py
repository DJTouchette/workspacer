import sys; sys.path.insert(0, str(__import__('pathlib').Path(__file__).resolve().parents[1]))
from wks import *
d=Display(int(os.environ.get("WKS_DISPLAY", 96))); a=App(d,local="v-scale",scale=2); b=app_bus(a); time.sleep(1); w=a.home/"work"; S=f"{SHOTS}/"; SB=(0,120,310,640)
def crop(n): a.shot(S+n+".png",(0,0,620,820))
try:
    for i in range(40): b.spawn(w/f"proj{i%4}",f"note {i}",f"Chat number {i+1}")
    time.sleep(5); a.click(80,205); a.key("Escape","shift+g",wait=2); crop("G")
    a.key("Escape","g","g",wait=1.5); a.wheel(150,400,12); crop("shift0"); b.spawn(w/"proj0","new","Newcomer"); time.sleep(3); crop("shift1")
    # new chat under a search
    a.key("Escape","g","g",wait=1); a.click(150,78); a.type("number 7"); crop("search0")
    # restart: last opened?
    a.key("Escape"); a.click(60,78); a.key("ctrl+a","BackSpace","Escape",wait=1); a.wheel(150,400,-60); a.click(80,290,wait=2); crop("before")
    a.quit(); a.start(); time.sleep(5); crop("after")
finally: a.quit(); d.stop()
