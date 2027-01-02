"""wks-native: a match far back in a chat of 9 MB while the agent writes; hub killed and back; engine's chat stopped and resumed while the match is open."""
from search_r2_ui_lib import *
import search_r2_ui_lib as lib
old = lib.texts
lib.texts = lambda n: [(w, t + (('\n\n' + 'heavy load ' * 280) if i % 2 else '')) for i, (w, t) in enumerate(old(n))]
rig, ids, tx = lib.base('r2ui-native3' + ''.join(sys.argv[1:]), n=3000); L = ids['long']; n = 0
def turns(k):
    global n
    for _ in range(k): rig.settled(L, 20); rig.say(L, '%s\nSAY newsaid%d' % ('\n'.join('TOOL echo w%d' % j for j in range(4)), n)); rig.has(L, 'newsaid%d' % n, 20); n += 1
def nums(): return [int(x) for x in re.findall(r'number\s?(\d+)x', app.text('nat3', app.CHAT))][:3]
app = App(rig, name='nat3')
try:
    rig.launch('claude', resume=L, cwd=rig.project + '/long'); time.sleep(3); rig.settled(L); rig.say(L, 'SAY resumed again'); rig.has(L, 'resumed again', 30)
    app.start()
    for b in (2400,):
        app.look('number%dx' % b, 2); app.keys('Return', pause=5); r = [nums()]
        for _ in range(5): turns(6); time.sleep(.8); r.append(nums())
        print('heavy', b, r, flush=True)
    app.look('number2610x', 2); app.keys('Return', pause=5); r = [nums()]; rig.restart(hard=True)
    for _ in range(5): time.sleep(2); r.append(nums())
    print('hub killed and back', r, flush=True); app.shot('nat3-back')
    app.look('number2500x', 2); app.keys('Return', pause=5); r = [nums()]; rig.settled(L); rig.end(L); time.sleep(3); r.append(nums()); rig.launch('claude', resume=L, cwd=rig.project + '/long'); time.sleep(3); r.append(nums()); turns(3)
    for _ in range(3): time.sleep(1); r.append(nums())
    print('resumed under it', r, flush=True); app.shot('nat3-resumed')
finally: app.close(); rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
