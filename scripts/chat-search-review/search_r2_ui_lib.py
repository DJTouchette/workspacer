"""Round 2, opening a match: a chat whose every message is known, and which one the view begins with."""
import os; os.environ.setdefault('COV_SHOTS', '/tmp/claude-0/s/163623402194/scratchpad/res/r2ui')
import re, sys, threading, random
from search_ui_tui import *; from search_ui_native import App
LIVECFG = ('long', 'live', 'sub')

def texts(n=3400, only=None):
    """(who, text); repeated phrases at known places, all else `common filler numberNx`."""
    out = []
    for i in range(n):
        back = n - i; who = 'user' if i % 2 == 0 else 'assistant'; t = 'common filler number%dx about nothing' % back
        if back in (300, 301, 302): t = 'please rerun the otter suite'
        if back in (60, 900, 2600): t = 'mend the beaver dam now'
        if 120 <= back <= 129: who = 'assistant'; t = 'lynx paw print' if back in (121, 124, 127) else 'run of one agent number%dx' % back
        if back == 1100: who = 'assistant'; t = '\n\n'.join('paragraph %d of one letter %s' % (k, 'with the puffin colony in it' if k in (5, 60, 110) else 'says little') for k in range(130))
        out.append((who, t))
    return out

def base(name, n=3400, cls=Rig):
    rig = cls(name); rig.start(); ids = {}
    for k in LIVECFG: os.makedirs(rig.project + '/' + k, exist_ok=True)
    c = json.load(open(rig.home + '/.claude.json'))
    for k in LIVECFG: c['projects'][rig.project + '/' + k] = {'hasTrustDialogAccepted': True}
    json.dump(c, open(rig.home + '/.claude.json', 'w'))
    ids['long'] = rig.launch('claude', 'SAY first answer badger', cwd=rig.project + '/long')
    ids['live'] = rig.launch('codex', 'SAY the live heron speaks', cwd=rig.project + '/live')
    assert rig.has(ids['long'], 'badger', 60) and rig.has(ids['live'], 'heron', 60)
    rig.settled(ids['long']); rig.end(ids['long']); tx = texts(n); rows(rig, ids['long'], rig.project + '/long', tx)
    time.sleep(1); rig.http('GET', '/search?q=otter'); print('indexed', o.until_indexed(rig, 90), flush=True)
    return rig, ids, tx

def backs(rig, id, tx, q):
    """How far back each listed hit is, in the order of the list."""
    st, r = rig.http('GET', '/search?limit=100&q=' + urllib.parse.quote(q))
    items = [n for n, i in o.chat_items(rig, '/sessions/%s/conversation' % id)]
    return [len(items) - items.index(h['item']) for h in r['results'] if h['session_id'] == id]

def body(s): return [l for l in (x[34:].strip(' │┃') for x in s.splitlines()[2:-5]) if l]
def top_of(s, tx):
    """How far back the first message on the screen is, by it and those after it."""
    have = {t for _, t in tx}; L = [l for l in body(s) if l in have]
    if not L: return None
    L = L[:10]; ts = [t for _, t in tx]
    at = [i for i in range(len(ts) - len(L) + 1) if ts[i:i + len(L)] == L]
    return [len(ts) - i for i in at]
def ok_at(s, tx, back): t = top_of(s, tx); return bool(t) and any(0 <= x - back <= 2 for x in t)

class T(T):
    def look(self, q, wait=.9, nth=0):
        """Waits for the answer: a busy machine is slow."""
        super().look(q, wait)
        for _ in range(25):
            if re.search(r'here|ended|stopped|·|you|agent|too|nothing|Type', '\n'.join(l[34:] for l in self.screen().splitlines()[3:8])) : break
            time.sleep(.2)
        self.list = self.screen()
        for _ in range(nth): self.keys('Down', pause=.06)
