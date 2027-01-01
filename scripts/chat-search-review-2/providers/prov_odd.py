"""prov_odd.py <how>...: a Claude transcript (main or a subagent's, of a running terminal, a running stream or a stopped session) is
made odd: fifo dir noperm gone empty half other huge. Meanwhile: every search answers soon, others' new words are found, its old words
stay, its chat can be read, it can be stopped and deleted; put back, all is found and no search says `importing` for ever."""
from search_life_lib import *
import threading
NOROOT = ['setpriv', '--bounding-set=-dac_override,-dac_read_search', '--inh-caps=-dac_override,-dac_read_search']
class R(Rig):
    def command(self, *a): return (NOROOT if a[0] == 'serve' else []) + super().command(*a)
rig = R('odd-' + '-'.join(sys.argv[1:])); rig.start(); n = 0
def fresh(k): globals().__setitem__('n', n + 1); return 'zebra%s%s' % (k, ''.join('abcdefghij'[int(c)] for c in '%03d' % n))
def timed(f, *a):
    t = time.time()
    try: r = f(*a)
    except Exception as e: r = repr(e)[:100]
    return r, round(time.time() - t, 1)
def probe(label, have, quiet=False):
    """One search of each word: how long, is it there, what does the answer say."""
    slow, inc = 0, None
    for w, id in have:
        r, s = timed(find, rig, w); slow = max(slow, s)
        if isinstance(r, str): fail('%s: search failed: %s after %s s' % (label, r, s)); return
        inc = r[1]
        if not any(h['session_id'] == id for h in r[0]): (print if quiet else fail)('%s: %s not found, incomplete=%s' % (label, w, r[1]))
    if slow > 3: fail('%s: a search took %s s' % (label, slow))
    return slow, inc
def odd(f, how):
    """Returns what puts it back."""
    keep = open(f).read(); os.rename(f, f + '.kept')
    back = lambda: (shutil.rmtree(f) if os.path.isdir(f) else os.path.lexists(f) and os.remove(f), os.rename(f + '.kept', f))
    if how == 'fifo': os.mkfifo(f)
    if how == 'dir': os.mkdir(f)
    if how == 'noperm': open(f, 'w').write(keep); os.chmod(f, 0)
    if how == 'empty': open(f, 'w')
    if how == 'half': open(f, 'w').write(keep[:len(keep) // 2])
    if how == 'other': open(f, 'w').write(json.dumps({'parentUuid': None, 'type': 'user', 'uuid': str(uuid.uuid4()), 'timestamp': '2027-01-01T00:00:00.000Z', 'sessionId': 'x', 'cwd': rig.project, 'message': {'role': 'user', 'content': 'strangerwords'}}) + '\n')
    if how == 'huge':
        pad = json.dumps({'type': 'progress', 'uuid': 'u', 'pad': 'x' * 100000}) + '\n'
        with open(f, 'w') as o_: o_.write(keep); [o_.write(pad) for _ in range(3000)]
    return back
try:
    other = rig.launch('claude', 'other\nSAY otherhello'); rig.has(other, 'otherhello'); rig.settled(other)
    for how in sys.argv[1:]:
        for state in ('pty', 'stream', 'stopped'):
            for what in ('main', 'child'):
                if os.environ.get('ONLY') and os.environ['ONLY'] not in state + ' ' + what: continue
                w, label = fresh('a'), '%s %s %s' % (how, state, what)
                s = rig.launch('claude', 'go\nCHILD kid%s 0 kid%s\nSAY %s' % (w, w, w), **({'transport': 'pty'} if state == 'pty' else {})); rig.has(s, w) or print('  no answer', label); rig.settled(s)
                f = glob.glob(rig.home + '/.claude/projects/*/%s%s' % (s, '.jsonl' if what == 'main' else '/subagents/*.jsonl'))[0]
                have = [(w, s), ('kid' + w, s)]; time.sleep(2.5); probe(label + ' before', have)
                if state == 'stopped': rig.end(s)
                back = odd(f, how)
                if how == 'huge' and state == 'stopped' and what == 'main': pass
                m = fresh('b'); rig.say(other, 'hey\nSAY ' + m); rig.has(other, m, 10)
                took = []
                for _ in range(3): took.append(probe(label, have + [(m, other)])); time.sleep(2.6)
                c, t1 = timed(rig.http, 'GET', '/sessions/%s/conversation' % s, None, 15)
                if t1 > 6 or isinstance(c, str): fail('%s: reading its chat took %s s: %s' % (label, t1, str(c)[:80]))
                e = ''
                if state != 'stopped': r, t2 = timed(rig.end, s, 15); e = 'end %s %ss' % (r, t2); r is True or fail('%s: %s' % (label, e))
                probe(label + ' ended', have); back(); time.sleep(5.2)
                rest = [probe(label + ' put back', have) for _ in range(4)]
                if rest[-1] and rest[-1][1]: time.sleep(8); rest.append(probe(label, have)); rest[-1][1] and fail('%s: put back, and searches still say %s' % (label, rest[-1][1]))
                if find(rig, 'strangerwords')[0] and how != 'other': fail('strangers')
                d, t3 = timed(rig.http, 'POST', '/sessions/%s/forget' % s, None, 20)
                if t3 > 6 or d[0] != 200: fail('%s: delete %s in %s s' % (label, str(d)[:100], t3))
                if find(rig, w)[0]: fail('%s: deleted and found' % label)
                print('%-24s searches (s, incomplete) %s; chat %s %ss; %s; back %s' % (label, took, c[0] if not isinstance(c, str) else c, t1, e, rest[-1:]), flush=True)
finally:
    print(subprocess.run("grep -c WARN %s/serve.log; grep WARN %s/serve.log | sed 's/.*WARN//' | cut -c1-140 | sort | uniq -c | sort -rn | head -8" % (rig.root, rig.root), shell=True, capture_output=True, text=True).stdout)
    over(rig)
