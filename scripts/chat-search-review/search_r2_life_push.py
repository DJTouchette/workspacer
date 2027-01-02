"""Paging with a small limit while a chat whose match was not shown yet says the word again: is its session still listed?"""
from search_r2_life_lib import *
rig = Rig('r2life-push'); P = 'antigravity'
def page(cur, limit=2, q='walrus'):
    r = rig.http('GET', '/search?limit=%d&q=%s%s' % (limit, q, '&cursor=' + cur if cur else ''))[1]; return r['results'], r.get('next')
try:
    rig.start(); xs = []
    for k in range(4): x = rig.launch(P, 'first\nSAY the walrus was here'); rig.has(x, 'walrus'); rig.settled(x); xs.append(x)
    time.sleep(65)   # older by a minute: lower in the list
    for n in range(7): o_ = rig.launch(P, 'hi %d\nSAY the walrus was here' % n); rig.has(o_, 'walrus')
    time.sleep(3)
    for again, x in zip((0, 1, 2, 3), xs):
        for bus in (False,):
            got, cur, n = [], None, 0; want = {(h['session_id'], h['item']) for h in find(rig, 'walrus')[0]}
            while True:
                h, cur = page(cur); got += [(i['session_id'], i['item']) for i in h]; n += 1
                if n == 1:
                    on1 = x in {a for a, _ in got}
                    for k in range(again): rig.say(x, 'go %d\nSAY the walrus was here' % k); time.sleep(.4); rig.settled(x)
                    time.sleep(1)
                if not cur: break
            lost = want - set(got); listed = x in {a for a, _ in got}
            print('   x says it %d more times after page 1 (x on page 1: %s): pages %d, matches lost %d, x listed at all: %s, twice %d' % (again, on1, n, len(lost), listed, len(got) - len(set(got))), flush=True)
            if not listed: bad('x lost after %d' % again)
finally: over(rig)
