#!/usr/bin/env python3
"""POST /sessions/:id/items answers 200: is the item there after a kill -9, and how long after the answer?   hubitems.py"""
from keep import *
b = NEXT; f = F('hubitems-' + b, 'c27'); rig = f.rig; env_ = rig.env; rig.env = lambda: dict(env_(), WORKSPACER_AGENT_SHIM='detach'); use(b)
try:
    rig.start(); ss = [begin(f, 'tp', 'pty', False), begin(f, 'th', 'stream', False), begin(f, 'te', 'stream', False)]; f.kill(ss[2]); time.sleep(1); n = 0
    for wait in (0, .3, 1, 2, 5, 0, 1):
        n += 1
        for s in ss: r = rig.http('POST', '/sessions/%s/items' % s.id, {'items': [dict(kind='board', id='b%d' % n, title='Load%d' % n, revision=1, via='hub', by={'who': 'agent'}, link={'open': 'board', 'target': 'b%d' % n})]}); assert r[0] == 200, r
        time.sleep(wait); rig.kill(); rig.start(); time.sleep(3); print('  kill -9 %.1f s behind the 200: kept in' % wait, [s.label for s in ss if any(i['kind'] == 'board' and i.get('id') == 'b%d' % n for i in rig.items(s.id))], 'of', [s.label for s in ss])
    up(f); print('  at last', {s.label: [i.get('id') for i in rig.items(s.id) if i['kind'] == 'board'] for s in ss}, {s.label: [w for k, t in texts(rig, s.id) for w in words(k, t)] == s.chat for s in ss})
finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
