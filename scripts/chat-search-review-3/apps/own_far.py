"""wks-native, a session's own chat of 2,600: find bar previous from a match 100 back to one 1300 and 2500 back. Run: COV_ROOTS=.. python3 own_far.py <tag>"""
from al import *
tag = sys.argv[1]; W = 'far herons call'; rig, ids = world('ownfar-' + tag, {'alfa': texts('alfa', 2600, alone={100: W, 1300: W, 2500: W})}, live=()); app = App(rig, name='own' + tag)
def see(what): t = app.text(None, app.CHAT); print('%-26s' % what, 'bar', re.findall(r'(\d+) ?[o0]f ?(\d+)', t), 'rows', re.findall(r'alfa\s?(\d+)', t)[:3], flush=True)
try:
    app.start(); app.find(W); app.keys('Return', pause=6); see('first hit')
    for k in ('Return', 'Return', 'Return', 'shift+Return', 'shift+Return'): app.keys(k, pause=6); see(k)
finally: app.close(); rig.close()
