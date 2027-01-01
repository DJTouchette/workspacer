#!/usr/bin/env python3
"""The shapes of ida_rewinds.py, compared with what has to be left, at once
after a read and 15 s later.  ida_rewinds2.py <n> [background]
background: the file grows while the background import is at it. Below 2500: a whole read is the newest 5000 items."""
from ida_lib import *
import ida_rewinds as shapes_of


def left(rows):
    """expected(), in little time: nothing here comes back but in `both`."""
    return expected(rows)


def main():
    n = int(sys.argv[1]); rig = IdaRig('ida-rewinds2'); rig.seed(); cases = []
    for shape in (shapes_of.flat, shapes_of.lone, shapes_of.saw, shapes_of.nested, shapes_of.both):
        for k in range(3):
            t = Tree('%s-%d' % (shape.__name__, k)); shape(t, n); id = str(uuid.uuid4()); rig.add(id, path=rig.file_of(id), transport='pty'); cases.append((shape.__name__, t, id, left(t.rows)))
    def cmp(when, name, id, want):
        got = ([str(x) for _, x in rig.chat(id)] if when == 'at once' else [x for _, x in rig.saved(id)]); miss = [x for x in want if x not in set(got)]; more = [x for x in got if x not in set(want)]
        check(got == want, '%s %s' % (name, when), 'want %d got %d, missing %d %s, too many %d %s, place %s' % (len(want), len(got), len(miss), miss[:4], len(more), more[:4], rig.one('select cursor from chats where session_id=?', id)))
    try:
        if 'background' not in sys.argv: rig.start(); time.sleep(13)
        else:
            for name, t, id, want in cases: open(rig.file_of(id), 'a').write(t.lines(0, len(t.rows) // 2))
            rig.start()
        for name, t, id, want in cases:
            half = len(t.rows) // 2
            if 'background' not in sys.argv: open(rig.file_of(id), 'a').write(t.lines(0, half)); rig.http('GET', '/sessions/%s/conversation?limit=50' % id, timeout=900)
            open(rig.file_of(id), 'a').write(t.lines(half)); rig.http('GET', '/sessions/%s/conversation?limit=50' % id, timeout=900); cmp('at once', name, id, want)
        time.sleep(15); print(rig.importing())
        for name, t, id, want in cases: rig.http('GET', '/sessions/%s/conversation?limit=50' % id, timeout=900); cmp('later', name, id, want)
    finally: rig.close(); report('rewinds2')


main()
