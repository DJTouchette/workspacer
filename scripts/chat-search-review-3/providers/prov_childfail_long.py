"""prov_childfail_long.py (waits 7 minutes instead of 45 s): one subagent's file cannot be read for a moment (a folder in its place, or no rights) while its stopped Claude session is looked at.
Then it is as before, and the chat goes on in a terminal outside. Are the chat's own new words found, and how soon? HOW=dir|noperm|gone."""
from search_life_lib import *
NOROOT = ['setpriv', '--bounding-set=-dac_override,-dac_read_search', '--inh-caps=-dac_override,-dac_read_search']
class R(Rig):
    def command(self, *a): return (NOROOT if a[0] == 'serve' else []) + super().command(*a)
rig = R('childfail'); how = os.environ.get('HOW', 'noperm')
def notes(): r = rig.http('GET', '/chats/import')[1]; return {k: r.get(k) for k in ('saved', 'gone', 'waiting', 'failed')}
try:
    rig.start(); ids = []
    for k in range(3): i = rig.launch('claude', 'go\nCHILD kid%d 0 kidword%s\nSAY parent%s' % (k, 'abc'[k], 'abc'[k])); rig.has(i, 'parent' + 'abc'[k]); rig.settled(i); ids.append(i)
    find(rig, 'parent'); time.sleep(1); [rig.end(i) for i in ids]; time.sleep(5.2); find(rig, 'parent'); time.sleep(3)
    f = [glob.glob(rig.home + '/.claude/projects/*/%s/subagents/*.jsonl' % i)[0] for i in ids[:2]]
    for x in f: os.rename(x, x + '.k'); os.mkdir(x) if how == 'dir' else (shutil.copy(x + '.k', x), os.chmod(x, 0)) if how == 'noperm' else None
    for i in ids: rig.outside(i, 'on\nSAY midway' + 'abc'[ids.index(i)])      # so that the chat is read, with its subagents
    time.sleep(5.2); print('   while it cannot be read:', [(w, len(find(rig, w)[0]) > 0) for w in ('midwaya', 'midwayb', 'midwayc', 'kidworda')], notes())
    for x in f: shutil.rmtree(x) if how == 'dir' else os.path.exists(x) and os.remove(x); os.rename(x + '.k', x)
    time.sleep(1)
    for k, i in enumerate(ids): rig.outside(i, 'on\nSAY later' + 'abc'[k])
    t = time.time(); seen = {}
    while time.time() - t < 420 and len(seen) < 3:
        for w in ('latera', 'laterb', 'laterc'):
            h, inc = find(rig, w)
            if any(x['kind'] == 'assistant' for x in h) and w not in seen: seen[w] = round(time.time() - t, 1)
        time.sleep(1)
    print('   it can be read again; new words found after:', seen, 'last incomplete:', inc, notes())
    if len(seen) < 3: fail('not found in 45 s, silently: %s' % (set(('latera', 'laterb', 'laterc')) - set(seen)))
    rig.http('GET', '/sessions/%s/conversation' % ids[0]); print('   after the chat of a was opened:', bool(find(rig, 'latera')[0]), bool(find(rig, 'laterb')[0]))
    rig.http('POST', '/chats/import'); time.sleep(4); print('   after an import of all:', bool(find(rig, 'laterb')[0]), notes())
finally: over(rig)
