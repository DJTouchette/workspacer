#!/usr/bin/env python3
"""What Claude writes of itself in sessions/<pid>.json, by version.   TERM_CLAUDE=<path> version.py"""
from term import *
t = T('version'); seen = []
def rec():
    while not t.over:
        for f in glob.glob(t.home + '/.claude/sessions/*.json'):
            try: v = json.load(open(f))
            except (OSError, ValueError): continue
            s = {k: v.get(k) for k in ('status', 'statusUpdatedAt', 'updatedAt', 'version')}
            if not seen or seen[-1] != s: seen.append(s)
        time.sleep(.02)
threading.Thread(target=rec, daemon=True).start()
try:
    time.sleep(1); t.send('SAY hi\nWAIT 3'); time.sleep(6); t.send('SAY said-old\nWAIT 15'); time.sleep(3); t.key('esc'); time.sleep(1.5); print('   composer after esc', t.composer()); [print('  ', s) for s in seen]
finally: t.close()
