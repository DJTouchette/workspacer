"""prov_manyrun.py <sessions> <subagents each> [release|dev]: that many Claude sessions run and say nothing. Do searches say `importing` although
there is nothing to read? 15 searches, one a second, then 15 every 100 ms. The release engine alone (no hub)."""
from search_life_lib import *
N, K = int(sys.argv[1]), int(sys.argv[2])
class E(Rig):
    def start(self):
        self.serve = subprocess.Popen([S + '/bin/%s/release/claudemon' % os.environ.get('BINV', 'head'), 'serve', '--hook-port', str(self.hook), '--api-port', str(self.api), '--db-path', self.root + '/data/state.db'], env=self.env(), cwd=self.root, stdout=open(self.root + '/serve.log', 'a'), stderr=subprocess.STDOUT, start_new_session=True)
        for _ in range(100):
            try: self.http('GET', '/health'); return
            except OSError: time.sleep(.1)
rig = E('many'); rig.start()
try:
    ids = []
    for n in range(N):
        kids = ''.join('CHILD k%d-%d 0 kid%d\n' % (n, k, n) for k in range(K)); ids.append(rig.launch('claude', 'go %d\n%sSAY yes sir' % (n, kids), engine=True, bin=CLAUDE, transport='stream')); time.sleep(.1)
    for i in ids: rig.has(i, 'yes sir', 60); rig.settled(i)
    find(rig, 'warm up'); time.sleep(8); print('   sessions running:', sum(rig.row(i).get('mode') == 'input' for i in ids), 'child files', len(glob.glob(rig.home + '/.claude/projects/*/*/subagents/*.jsonl')), 'load', os.getloadavg()[0])
    for pause in (1, .1, 6):
        r = []
        for _ in range(15 if pause < 6 else 4): t = time.time(); h, inc = find(rig, 'yes sir'); r.append((round(time.time() - t, 2), bool(inc), len(h))); time.sleep(pause)
        print('   every %s s: (s, incomplete, hits)' % pause, r, flush=True)
finally: over(rig)
