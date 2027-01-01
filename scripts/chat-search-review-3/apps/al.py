"""Shared by my scripts: long stopped chats of known texts (claude stand-in, rows added to its transcript), and a checked terminal client.
Every message of chat `alfa` says "alfa number<k>", k = messages from the end, so an opened message can be told from all others."""
import sys, os, re
sys.path.insert(0, '/tmp/claude-0/s/685939380405/scratchpad/kit')
from search_ui_lib import *; from apps_lib import Tui, Native, trim
import random

SAME = (40, 41, 300, 301, 302, 700, 701, 1000)


_rows = rows
def rows(rig, id, cwd, said):
    """Like the kit's, but with times after the chat's own (the kit's are before its first message)."""
    path = glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % id)[0]; n = len(open(path).readlines()); _rows(rig, id, cwd, said)
    lines = open(path).read().splitlines(); step = float(os.environ.get("STEP", min(10.0, 300.0 / len(said)))); now = datetime.datetime.now(datetime.timezone.utc)
    for i in range(n, len(lines)):
        r = json.loads(lines[i]); r['timestamp'] = (now + datetime.timedelta(seconds=step * (i - n + 1))).strftime('%Y-%m-%dT%H:%M:%S.%f')[:-3] + 'Z'; lines[i] = json.dumps(r)
    open(path, 'w').write('\n'.join(lines) + '\n')


def texts(tag, n, same=SAME, alone=()):
    """alone: k -> text for messages of their own."""
    out = []
    for i in range(n):
        k = n - i; t = '%s%dq is common filler' % (tag, k)
        if k in same: t = 'please rerun the otter suite'
        if k in dict(alone): t = dict(alone)[k]
        out.append(('user' if i % 2 == 0 else 'assistant', t))
    return out


def world(name, chats, cls=Rig, live=('codex',), config=''):
    """chats: {tag: [(who, text)]}. Claude chats, stopped, continued in their file. Returns rig, ids."""
    rig = cls(name); rig.start(); ids = {}
    c = json.load(open(rig.home + '/.claude.json'))
    for k in chats: os.makedirs(rig.project + '/' + k, exist_ok=True); c['projects'][rig.project + '/' + k] = {'hasTrustDialogAccepted': True}
    json.dump(c, open(rig.home + '/.claude.json', 'w'))
    for k in chats: ids[k] = rig.launch('claude', 'SAY opening %s' % k, cwd=rig.project + '/' + k)
    for p in live:
        os.makedirs(rig.project + '/live-' + p, exist_ok=True)
        ids[p] = rig.launch(p, 'SAY live %s begins' % p, cwd=rig.project + '/live-' + p)
    for k in chats:
        assert rig.has(ids[k], 'opening ' + k, 60), rig.chat(ids[k])
        rig.settled(ids[k]); rig.end(ids[k]); rows(rig, ids[k], rig.project + '/' + k, chats[k])
    for p in live: assert rig.has(ids[p], 'live %s begins' % p, 60), rig.chat(ids[p])
    time.sleep(1); rig.http('GET', '/search?q=opening'); print('indexed', o.until_indexed(rig, 200), flush=True)
    return rig, ids


def expect(rig, q, n, hub=None):
    """What the n-th match of `q` is, by the engine: (session, item, the whole text of it)."""
    hit = rig.bus('sessions.search', {'query': q, 'limit': 100})['results'][n]
    return hit


class T(Tui):
    LEAD = 'Space'

    def find(self, q, nth=0, esc=True, wait=.9):
        """Search; the rows of the list; selects the nth."""
        if esc:
            for _ in range(4): self.keys('Escape', pause=.06)
        self.keys(self.LEAD, '/', pause=.15); self.type(q, wait)
        until(lambda: 'searching' not in self.screen(), 10); self.list = self.screen()
        for _ in range(nth): self.keys('Down', pause=.06)

    def go(self, *at):
        """Enter; the chat's lines at each of those seconds after."""
        self.keys('Enter', pause=0); t = time.time(); out = []
        for a in at: time.sleep(max(0, t + a - time.time())); out.append(self.body())
        return out

    def body(self):
        s = self.screen().splitlines()
        return [l[self.side(s):].strip(' │┃') for l in s[1:-3]]

    def side(self, s): return 34

    def numbers(self, body, tag=r'[a-z]+'): return re.findall(r'\b(%s\d+q)\b' % tag, '\n'.join(body))


def until(test, wait=20, every=0.2):
    end = time.time() + wait
    while True:
        got = test()
        if got or time.time() > end: return got
        time.sleep(every)


class App(Native):
    def find(self, q, esc=True, wait=1.8, down=0):
        if esc: self.keys('Escape', pause=.3)
        self.keys('ctrl+k', pause=.6); until(lambda: 'Enter open' in self.text(), 6, .2) or (print('    (Ctrl+K did not open the palette, again)'), self.keys('ctrl+k', pause=.6), until(lambda: 'Enter open' in self.text(), 10, .2)); self.type(q, wait);  # not before the palette is there
        self.list = until(lambda: (lambda t: 'MESSAGES' in t and t)(self.text()), 25, .3) or self.text()  # a busy machine is slow
        for _ in range(down): self.keys('Down', pause=.1)
    def tops(self, ats, tag=r'(?:alfa|beta)'):
        t = time.time(); out = []
        for a in ats:
            time.sleep(max(0, t + a - time.time())); self.last = self.text(None, self.CHAT)
            out.append(re.findall(r'(%s)\s?(\d+)' % tag, self.last))
        return out


def _bus(self, method, params=None, timeout=90, _old=Rig.bus):
    """The rig's socket is never read between calls and may be dropped: then a new one."""
    from websockets.exceptions import ConnectionClosed
    try: return _old(self, method, params, timeout)
    except ConnectionClosed: self.ws = None; return _old(self, method, params, timeout)


Rig.bus = _bus


T.search_open = lambda self: 'search in chats' in self.screen()
