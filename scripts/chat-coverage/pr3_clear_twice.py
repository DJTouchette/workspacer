#!/usr/bin/env python3
"""/compact, /cost, an interrupted and a failed turn, then /clear and a turn:
what is added to a Claude chat a second time when it stops, restarts, resumes?"""
import collections, sys
if len(sys.argv) < 2: sys.argv.append('claude')
import pr3_more as M
from agents_lib import *
rig = M.rig = AgentsRig('pr3-clear-twice'); M.rig.start = M.start; M.start.__globals__['rig'] = rig
plain = lambda: [(i['kind'], str(i.get('text') or i.get('output') or i.get('name') or '')[:40].strip()) for i in rig.items(id)]


def look(when):
    global had
    now = plain(); more = collections.Counter(now) - collections.Counter(had); less = collections.Counter(had) - collections.Counter(now)
    print('%-4s %-12s %d items; more %s, less %s' % ('FAIL' if more or less else 'ok', when, len(now), dict(more), dict(less)), flush=True); had = now


try:
    rig.start(); id = rig.launch('claude', 'SAY zero-jay'); rig.has(id, 'zero-jay'); rig.settled(id)
    say = lambda t, w=None: (rig.settled(id), rig.say(id, t + ('\nSAY ' + w if w else '')), rig.has(id, w, 20) if w else time.sleep(3), rig.settled(id, 20))
    say('/cost'); say('/compact'); rig.say(id, 'SLOW 9\nSAY cut cut cut cut'); time.sleep(4); rig.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'}); time.sleep(1); say('FAIL 400'); say('q', 'one-jay')
    if 'noclear' not in sys.argv: say('/clear'); say('q', 'two-jay')
    time.sleep(1); had = plain(); print(had)
    rig.restart(); time.sleep(3); look('killed+up'); rig.end(id); time.sleep(1.5); look('stopped'); look('read again'); rig.restart(); look('stopped+up')
    rig.launch('claude', 'SAY res-jay', resume=id); rig.has(id, 'res-jay'); rig.settled(id); had += [('user_message', 'SAY res-jay'), ('assistant_text', 'res-jay')]; look('resumed'); rig.end(id); time.sleep(1.5); look('stopped'); print(plain())
finally: rig.close()
