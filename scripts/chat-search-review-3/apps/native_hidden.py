"""wks-native with main's new sidebar: matches in a chat that is in Done, in Later, archived, closed (only History knows it), in a folder a filter hides; the chat opens at the match and its row is listed.
Run: COV_ROOTS=.. python3 native_hidden.py"""
from al import *
names = ('alfa', 'beta', 'gama', 'delta', 'epsi'); rig, ids = world('hidden', {c: texts(c, 300) for c in names}); app = App(rig, name='hidden'); good = []
try:
    for m, c in (('sessionTriage.done', 'alfa'), ('sessionTriage.later', 'beta'), ('sessionArchive.set', 'gama'), ('sessions.close', 'delta')):
        try: r = rig.bus(m, {'sessionId': ids[c], 'archived': True}); print(c, m, 'ok')
        except Exception as e: print(c, m, e)
    app.start(); print('sidebar before:', app.text('hid-before', app.SIDE).replace('\n', ' | '))
    for c, k in (('alfa', 200), ('beta', 250), ('gama', 120), ('delta', 280), ('epsi', 90), ('alfa', 55)):
        app.find('%s%dq' % (c, k)); app.keys('Return', pause=4); t = app.text('hid-%s%d' % (c, k), (325, 145, 925, 640)); got = re.findall(r'%s\s?(\d+)' % c, t)[:3]; side = app.text(None, app.SIDE).replace('\n', ' | '); ok = bool({str(k), str(k - 1)} & set(got[:2])); good.append(ok)
        print('ok  ' if ok else 'FAIL', c, k, got, '| row in the sidebar:', c in side, flush=True)
    print('sidebar after:', side); print('good', sum(good), 'of', len(good))
finally: app.close(); rig.close()
