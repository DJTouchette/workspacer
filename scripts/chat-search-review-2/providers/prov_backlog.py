"""prov_backlog.py <sessions> <subagents each> <searches at once> : after a burst of searches (each waits half a second at most), how long do later ones
say `importing`, with sessions that run and say nothing? Release engine alone. STATE=stopped: the sessions have ended."""
import sys as _s; _a = _s.argv[:]; _src = open(__import__('os').path.dirname(__import__('os').path.abspath(__file__)) + '/prov_manyrun.py').read(); exec(_src[:_src.index("    for pause in")] .rstrip().rsplit('\nfinally', 1)[0] + '\nexcept BaseException: over(rig); raise')
import threading
try:
    M = int(_a[3]); r = []
    if os.environ.get('STATE') == 'stopped': [rig.http('POST', '/sessions/%s/signal' % i, {'signal': 'SIGTERM'}) for i in ids]; time.sleep(6)
    def one(): t = time.time(); h, inc = find(rig, 'yes sir'); r.append((round(time.time() - t, 2), bool(inc)))
    t0 = time.time(); ts = [threading.Thread(target=one) for _ in range(M)]; [t.start() for t in ts]; [t.join() for t in ts]; print('   burst of %d: %.1f s, %d incomplete' % (M, time.time() - t0, sum(x[1] for x in r)), flush=True)
    line = []
    for _ in range(40): t = time.time(); h, inc = find(rig, 'yes sir'); line.append('%.0f:%s' % (t - t0, 'IMPORTING' if inc else 'ok')); time.sleep(1)
    print('   seconds after the burst:', *line, '; import of all running:', rig.http('GET', '/chats/import')[1].get('running'), 'load', os.getloadavg()[0])
finally: over(rig)
