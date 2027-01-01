#!/usr/bin/env python3
"""What the engine says of the import from its start on, each half second, and
the row of a History page opened at once; then how often it is there when the
page is reloaded on History, and when History is opened from the list.
   pr3_import_row.py claude|codex"""
from web_lib import *
provider = sys.argv[1]; rig = WebRig('import-row-' + provider)
try:
    rig.start(); ids = [rig.launch(provider, 'q-%d-old\nSAY a-%d-kiwi' % (i, i)) for i in range(6)]
    for i, id in enumerate(ids): rig.has(id, 'a-%d-kiwi' % i, 90); rig.settled(id); rig.end(id)
    rig.stop(); [os.remove(rig.root + '/data/' + f) for f in os.listdir(rig.root + '/data') if f.startswith('chats.db')]
    b = Browser(rig); rig.start(); n = Next(b, 'h'); n.hash('#/history'); last = None; began = time.time()
    while time.time() - began < 30:
        now = json.dumps(rig.bus('sessions.chatImport', {})), n.text('[data-import]').replace('\n', ' ')
        if now != last: print('%5.1f s  engine %s\n         page %r' % (time.time() - began, now[0][:260], now[1]), flush=True); last = now
        time.sleep(.5)
    print('ok  ' if last[1] else 'FAIL', 'the page opened at the start has the row')
    for how in ('reloaded on History', 'History opened from the list'):
        had = 0
        for k in range(10):
            n.hash('#/history' if how.startswith('re') else '#/'); n.reload(); time.sleep(3)
            if not how.startswith('re'): n.hash('#/history'); time.sleep(2)
            had += bool(n.text('[data-import]'))
        print('ok  ' if had == 10 else 'FAIL', '%s: the row is there %d of 10 times' % (how, had), flush=True)
finally: rig.close()
