#!/usr/bin/env python3
"""From the app's send to Claude's own record of the prompt (its row's time, to the ms), in a terminal at rest.
   quickness.py plain|cleared [busy] [times]      cleared: after an interrupt before the first word; busy: all of it on one core with 6 others at work there"""
from lib import *
how = sys.argv[1]; busy = 'busy' in sys.argv; times = int(next((x for x in sys.argv[2:] if x.isdigit()), '12')); hogs = []
if busy: core = {3}; os.sched_setaffinity(0, core); hogs = [subprocess.Popen(['python3', '-c', 'while 1: pass']) for _ in range(6)]
rig = ERig('quick-%s%s' % (how, '-busy' * busy), retries=3); took = []
try:
    rig.start(wait=180); s = S(rig, 'aa', 'pty'); w, t = s.prompt(); s.id = rig.launch('claude', t, transport='pty'); rig.watch(s.id); rig.has(s.id, 'said-' + w, 120); rig.settled(s.id, 60); time.sleep(3)
    for i in range(times):
        if how == 'cleared': w, t = s.prompt(['WAIT 30']); rig.say(s.id, t); until(lambda: 'ask-' + w in str(rig.requests()[-1:]), 60, .05); time.sleep(1.5); rig.esc(s.id); until(lambda: rig.row(s.id).get('mode') == 'input', 60, .05); time.sleep(1)
        w, t = s.prompt(); at = time.time(); rig.say(s.id, t); own = lambda: next((r['timestamp'] for r in map(json.loads, rig.last_rows(30)) if r.get('type') == 'user' and ('ask-' + w) in json.dumps(r['message'])), None); stamp = until(own, 60, .05)
        if isinstance(stamp, str): import datetime; took.append(round((datetime.datetime.fromisoformat(stamp.replace('Z', '+00:00')).timestamp() - at) * 1000))
        else: took.append(None)
        until(lambda: any(r['answer'].get('text') == 'said-' + w for r in rig.requests()), 60, .1); until(lambda: rig.row(s.id).get('mode') == 'input', 60, .1); time.sleep(1.5)
    good = sorted(x for x in took if x is not None); print('ms', took); print('median %s, least %s, most %s, none %d' % (good[len(good) // 2], good[0], good[-1], took.count(None)))
finally: [h.kill() for h in hogs]; finish(rig, 'quickness ' + ' '.join(sys.argv[1:]))
