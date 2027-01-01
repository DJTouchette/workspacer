"""/m-next: reach by distance, odd words, marks in the chat, an open chat, folded work, damaged/old notices."""
from search_ui_next import *
import urllib.parse
def run(name):
    rig, ids = make(name, cls=WebRig, subagent=False); b = Browser(rig)
    try:
        p = N(b, init=WATCH)
        for back in (1300, 1480, 1520, 1700, 2100): 
            p.search('number%dx' % back); got = p.land(0, 6); print('back', back, got[0] or 'NOT REACHED', got[1], flush=True)
        # one running chat with many kinds of words
        live = ids['live']
        said = ['Straße und café', '東京タワーへ行く', 'ﬁnal oﬃce', 'emoji 👩‍👩‍👧 family', 'fn main() { x::<u8>(42) }', 'see **bold otter** and `code mango` here', '[a link](http://x.test/kumquat) end', '| a | b |\n|---|---|\n| cellfig | 2 |', '```\nlet blockplum = 1;\n```', 'ends with PR 77 and 1423']
        for n, t in enumerate(said):
            rig.say(live, 'turn %d\nSAY %s' % (n, t.split('\n')[0])) if '\n' not in t else rig.say(live, t)
            rig.settled(live); time.sleep(.5)
        time.sleep(1)
        for q in ('strasse', 'CAFE', '東京', 'タワー', 'final', 'office', '👩‍👩‍👧', '👧', 'x::<u8>', '"bold otter" mango', 'kumquat', 'cellfig', 'blockplum', '77', '#77', '42', 'http://x.test', 'see here'):
            hits = p.search(q)
            if not hits: print('NOHIT', q, o.pages(rig, q)[0][:1]); continue
            got = p.land(0, 6); print(repr(q), hits[0][1], hits[0][0].split('\n')[0][:60], '->', [g[0][:60] for g in got[0]] or got, flush=True)
        # a hit while that chat is open and at the bottom, from the same page twice
        print(p.said())
    finally: b.close(); rig.close()
run('ui-next3')
