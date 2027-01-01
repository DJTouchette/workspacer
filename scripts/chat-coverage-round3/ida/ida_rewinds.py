#!/usr/bin/env python3
"""Time and memory of files with thousands of rewinds of several shapes: the
import, the same file grown by half, a second read, and a real Claude terminal
resumed on it.   ida_rewinds.py [n ...]   COV_BIN=<build>"""
from ida_lib import *


def flat(t, n):
    """All after one reply, every one answered."""
    a = t.reply(t.user(None))
    for _ in range(n): last = t.reply(t.user(a))
    return last
def lone(t, n):
    a = t.reply(t.user(None))
    for _ in range(n): last = t.user(a)
    return t.reply(last)
def saw(t, n):
    """Messages in a row, then back by one more each time."""
    at = [t.reply(t.user(None))]
    for _ in range(n // 2): at.append(t.user(at[-1]))
    for k in range(n // 2 - 1, 0, -1): last = t.user(at[k])
    return t.reply(last)
def nested(t, n):
    """Ten turns on, nine back, and so forth: the conversation does grow."""
    at = [t.reply(t.user(None))]
    while len(t.rows) < 2 * n:
        for _ in range(10): at.append(t.reply(t.user(at[-1])))
        del at[-9:]
    return at[-1] if t.rows[-1]['uuid'] == at[-1] else t.reply(t.user(at[-1]))
def both(t, n):
    """Two writers from one reply on, in turns."""
    a = b = t.reply(t.user(None))
    for _ in range(n // 2): a = t.reply(t.user(a)); b = t.reply(t.user(b))
    return b


def rss(rig):
    tot = {}
    for l in open('/proc/%d/status' % rig.serve.pid):
        if l.startswith(('VmRSS', 'VmHWM')): tot[l[:5]] = int(l.split()[1]) // 1024
    return tot


def quick(rows):
    """expected() is for small files; here what the shape says."""
    return None


def main():
    sizes = [int(x) for x in sys.argv[1:]] or [5000, 20000]
    rig = IdaRig('ida-rewinds'); rig.seed(); cases = []
    for n in sizes:
        for shape in (flat, lone, saw, nested, both):
            t = Tree('%s-%d' % (shape.__name__, n)); shape(t, n); id = str(uuid.uuid4()); rig.add(id, path=rig.file_of(id), transport='pty'); cases.append((shape.__name__, n, t, id))
    try:
        rig.start(); print(rss(rig))
        for name, n, t, id in cases:
            half = len(t.rows) // 2; out = []
            for a, b in ((0, half), (half, None), (None, None)):
                if a is not None: open(rig.file_of(id), 'a').write(t.lines(a, b))
                s = time.time(); st, r = rig.http('GET', '/sessions/%s/conversation?limit=50' % id, timeout=900); out.append(round(time.time() - s, 1))
            other = str(uuid.uuid4()); print('%-7s %6d rows %6d: half %.1f s, grown %.1f s, again %.1f s, %s items in the store, %s' % (name, n, len(t.rows), *out, rig.one("select count(*) from items i join chats c on c.rowid=i.chat where c.session_id=?", id)[0][0], rss(rig)), flush=True)
            check(st == 200 and out[2] < 2 and max(out) < 60, '%s %d in time' % (name, n), (st, out))
        for name, n, t, id in cases:
            if n != sizes[-1]: continue
            s = time.time(); rig.launch('claude', 'SAY on-after-rewinds', resume=id, transport='pty', engine=None); ok = rig.has(id, 'on-after-rewinds', 120); print('%-7s resumed in a terminal and answered: %s after %.1f s' % (name, ok, time.time() - s), rss(rig), flush=True); rig.settled(id); rig.end(id)
    finally: rig.close(); report('rewinds')


if __name__ == "__main__": main()
