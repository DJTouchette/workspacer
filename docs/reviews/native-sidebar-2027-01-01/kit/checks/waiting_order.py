import sys; sys.path.insert(0, str(__import__('pathlib').Path(__file__).resolve().parents[1]))
from wks import *
d=Display(int(os.environ.get("WKS_DISPLAY", 96))); a=App(d,local="old1",scale=2); b=app_bus(a); time.sleep(1); w=a.home/"work"
SB=(0,0,310,820); S=f"{SHOTS}/"
try:
    b.spawn(w/"billing","{ask Delete the old invoices table?}","Invoice clean-up"); time.sleep(.5)
    b.spawn(w/"billing","{hang}","Long migration"); time.sleep(.5)
    m=b.spawn(w/"uploader","hi","Release manager"); time.sleep(1)
    k=b.spawn(w/"uploader","{approve}","Release worker",parentSessionId=m,dispatchOwnerSessionId=m); time.sleep(.5)
    for i in range(14): b.spawn(w/"website",f"note {i}",f"Website task {i+1}"); time.sleep(.15)
    time.sleep(4)
    print([(r["label"],r["mode"],r.get("parentSessionId")) for r in b.rows()][:5])
    a.shot(S+"buried.png")
    a.key("ctrl+j",wait=1.5); a.shot(S+"buried-ctrlj.png"); a.key("ctrl+j",wait=1.5); a.shot(S+"buried-ctrlj2.png")
    # chip
    at=a.find("SESSIONS",SB); print(at); a.click(162,96); a.shot(S+"buried-chip.png")
finally: a.quit(); d.stop()
