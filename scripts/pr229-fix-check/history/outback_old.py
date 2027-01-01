#!/usr/bin/env python3
"""A message said outside of Workspacer (or while the engine was away) in a chat of a Codex before 0.155, which gives it no id: can the user go back to it?   outback_old.py"""
from hist_lib import *
r = HistRig('obo', 'stream'); NEW = rig_module.CLIS
try:
    rig_module.CLIS = '/home/user/rev/cli%s/node_modules/.bin' % (sys.argv[1:] or ['149'])[0]; r.start(); id = r.first(); r.end(id); time.sleep(1); o = Outside(r, thread_of(r, id)); o.turn('Q2 z\nSAY end-2'); o.close(); r.resume(id); r.turn(id, 'Q3 c\nSAY end-3', 'end-3')
    print([(i.get('uuid'), i['text'][:4]) for i in r.items(id) if i['kind'] == 'user_message'])
    for q in ('Q3', 'Q2'):
        try: print('back', q, r.bus('sessions.revert', {'sessionId': id, 'userMessageId': r.mid(id, q)})['ok'])
        except Refused as e: print('back', q, 'refused', str(e)[:200])
        try: f = r.bus('launch.fork', {'sessionId': id, 'atMessageId': r.mid(id, q)}); print('fork', q, 'ok')
        except (Refused, TypeError) as e: print('fork', q, 'refused', str(e)[:200])
finally: r.close()
