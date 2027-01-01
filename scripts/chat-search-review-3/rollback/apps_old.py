"""The older hub and the older terminal and desktop app on what the newer ones left: head serve + head wks-tui + head wks-native, then each older hub with fc's apps (the oldest built), then head again.
   apps_old.py      source kit/env.sh first"""
import os, sys
sys.path.insert(0, '/tmp/claude-0/s/685939380405/scratchpad/kit')
os.environ.setdefault('COV_SHOTS', '/tmp/claude-0/s/685939380405/scratchpad/roots/r3/rollback/shots')
import rig as shared, apps_lib
from apps_lib import *
def use(hub, app): shared.BIN = S + '/bin/%s/dev' % hub; apps_lib.BIN = S + '/bin/%s/dev' % app
rig = Rig('apps-old'); names = {}
def look(phase):
    t = Tui(rig, name='t-' + phase.replace(' ', ''))
    try:
        t.start()
        for p, w in names.items(): t.open(row(p)); ok, why = t.wait(w, 20); check(phase, 'terminal app', 'opens the chat of ' + p, ok, why)
    except Exception as e: check(phase, 'terminal app', 'starts', False, repr(e) + t.screen()[-300:])
    finally: t.close()
    a = Native(rig)
    try:
        a.start(session=ids['copilot']); got = until(lambda: 'otter' in a.text() and 'walrus' in a.text(), 40, 2); a.shot('native-' + phase.replace(' ', '')); check(phase, 'desktop app', 'starts and shows the chat', bool(got), a.text()[:300])
    except Exception as e: check(phase, 'desktop app', 'starts and shows the chat', False, repr(e)[:400])
    finally: a.stop() if hasattr(a, 'stop') else a.close()
try:
    use('head', 'head'); rig.start(); time.sleep(4); ids = {}
    for p in ('copilot', 'claude', 'acp'): ids[p] = named(rig, p, 'otter question\nSAY walrus answers ' + p); names[p] = 'walrus answers ' + p; rig.has(ids[p], names[p], 120); rig.settled(ids[p])
    look('head')
    for hub in ('pr3', 'main', 'fc'):
        rig.stop(); use(hub, 'fc'); rig.start(); look(hub + ' hub')
    rig.stop(); use('head', 'head'); rig.start(); look('head again')
finally: rig.close(); done(rig, 'apps_old')
