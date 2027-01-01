"""search_life_phases.py <provider[:transport]>..."""
from search_life_lib import *
who = sys.argv[1:]; rig = Rig('life-' + '-'.join(w.replace(':', '') for w in who)); ids = {}
W = lambda p, n: 'zeb%s%s' % (''.join(c for c in p if c.isalpha()), 'abcdefgh'[n])
def ask(p, n, slow=''): return 'quail%s\nTHINK secretthought%s\nTOOL echo $((1000+%d))-toolout\n%sSAY %s done answer here' % (W(p, n), W(p, n), n, slow, W(p, n))
def phase(name, upto):
    see(rig, name, list(ids.values()), [(W(p, n), i) for p, i in ids.items() for n in range(upto + 1)] + [('quail' + W(p, n), i) for p, i in ids.items() for n in range(upto + 1)], [('%d-toolout' % (1000 + n), None) for n in range(upto + 1)])
def wait(n):
    for p, i in ids.items():
        if not rig.has(i, W(p, n), 40): print('  (no answer %d from %s: %s)' % (n, p, str(rig.chat(i)[-2:])[:200]))
        rig.settled(i, 20)
try:
    rig.start()
    for p in who:
        prov, _, tr = p.partition(':')
        try: ids[p] = rig.launch(prov, ask(p, 0), **({'transport': tr} if tr else {}))
        except Exception as e: print('LAUNCH', p, str(e)[:300])
    wait(0); phase('running', 0)
    for p, i in ids.items(): rig.say(i, ask(p, 1, 'SLOW 6\n'))
    time.sleep(3.5); rig.kill(); rig.start(); phase('killed mid-answer', 0); wait(1); phase('after that answer', 1)
    rig.stop(); rig.start(); phase('clean restart', 1)
    for i in ids.values(): rig.end(i, 10)
    phase('stopped', 1); rig.kill(); rig.start(); phase('stopped, killed', 1)
    for p, i in list(ids.items()):
        try: rig.resume(p.split(':')[0], i); rig.say(i, ask(p, 2))
        except Exception as e: print('RESUME', p, str(e)[:200])
    wait(2); phase('resumed', 2)
finally: over(rig)
