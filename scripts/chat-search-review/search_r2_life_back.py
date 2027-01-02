"""codex [pty]: take a turn back and search every 50 ms; kill -9 within the first second and search from the first moment; the same words again; go on; fork and revert one side; compaction then revert."""
from search_r2_life_lib import *
tr = {'transport': sys.argv[1]} if len(sys.argv) > 1 else {}; rig = Rig('r2life-back' + ''.join(sys.argv[1:])); al = 'abcdefghijklmnop'
try:
    rig.start(); a = rig.launch('codex', 'askzero\nSAY saidzero ok', **tr); rig.has(a, 'saidzero', 40); rig.settled(a); n = 0
    for delay in (None, None, 0, .1, .25, .45, .7, 1.0):
        w = 'rev' + al[n] * 3; n += 1; turn(rig, a, w)
        if n % 2 == 0: time.sleep(11)   # indexed
        if not hits(rig, 'said' + w, a)[0]: bad('not found before %s' % w)
        revert(rig, a, 'ask' + w)
        if delay is None:
            f, k = watch(rig, ['ask' + w, 'said' + w], a, 3); print('   reverted, %d searches, shown %d' % (k, len(f)), f[:3], flush=True)
            if f: bad('taken back shown %s' % f[:3])
        else:
            time.sleep(delay); rig.kill(); f, k = start_and_poll(rig, ['ask' + w, 'said' + w], a, 4); print('   killed %.2f after, %d searches, shown %d' % (delay, k, len(f)), f[:3], f[-1:], flush=True)
            if f: bad('taken back shown after kill at %s: %s..%s' % (delay, f[0], f[-1]))
            rig.settled(a)
        see(rig, 'after ' + w, [a], [('saidzero', a)], [('ask' + w, a), ('said' + w, a)])
    # the same words again
    for r in range(3):
        turn(rig, a, 'again'); revert(rig, a, 'askagain')
        if r == 1: rig.kill(); rig.start(); rig.settled(a)
        turn(rig, a, 'again')
        for name, do in (('now', lambda: 0), ('killed', lambda: (rig.kill(), rig.start(), rig.settled(a)))):
            do(); time.sleep(.5); c = [len(hits(rig, q, a)[0] or ()) for q in ('askagain', 'saidagain')]; print('   same words', r, name, c, flush=True)
            if c != [1, 2]: bad('same words again %s %s: %s' % (r, name, c))
        revert(rig, a, 'askagain')
    see(rig, 'taken back again', [a], [('saidzero', a)], [('askagain', a), ('saidagain', a)])
    # fork, revert one side
    turn(rig, a, 'both'); r = rig.bus('launch.fork', {'sessionId': a}); b = r['sessionId']; rig.settled(b); time.sleep(1)
    try: revert(rig, b, 'askboth')
    except Exception as e: print('   revert of a fork', str(e)[:200])
    see(rig, 'fork taken back', [a, b], [('saidboth', a), ('saidzero', b)], [('saidboth', b), ('askboth', b)])
    turn(rig, b, 'side'); rig.kill(); rig.start(); rig.settled(b); see(rig, 'fork went on, killed', [a, b], [('saidboth', a), ('saidside', b)], [('saidboth', b), ('saidside', a)])
    revert(rig, a, 'askboth'); turn(rig, b, 'both'); see(rig, 'other side back', [a, b], [('saidboth', b)], [('saidboth', a)])
    # compaction then revert
    turn(rig, a, 'early'); turn(rig, a, 'late'); print('   compact', str(rig.tried(lambda: rig.bus('sessions.compact', {'sessionId': a}, timeout=60)))[:100]); time.sleep(3); rig.settled(a); turn(rig, a, 'after')
    for w in ('after', 'late'):
        print('   revert past compaction', w, str(rig.tried(lambda: revert(rig, a, 'ask' + w)))[:200])
        chat = str(rig.chat(a)); gone = [x for x in ('after', 'late') if 'said' + x not in chat]; print('   gone', gone); time.sleep(.3)
        see(rig, 'compacted, back ' + w, [a], [('saidearly', a)], [('said' + x, a) for x in gone])
    for i in (a, b): rig.end(i, 10)
    see(rig, 'stopped', [a, b], [('saidearly', a), ('saidside', b)], [('said' + x, a) for x in gone] + [('saidagain', None)])
    rig.stop(); rig.start(); see(rig, 'restarted', [a, b], [('saidearly', a), ('saidside', b)], [('said' + x, a) for x in gone] + [('saidagain', None)]); time.sleep(12); rig.resume('codex', a); turn(rig, a, 'resumed'); see(rig, 'resumed', [a, b], [('saidresumed', a), ('saidearly', a)], [('said' + x, a) for x in gone] + [('saidagain', None)])
finally: over(rig)
