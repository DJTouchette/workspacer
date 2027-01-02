#!/usr/bin/env python3
"""Chats with addresses of pull requests and tickets in messages and answers, and items put in by the Hub: each link once,
and every message once, over a start, an import, a rewind, a resume, a fork, kill -9, H_BACK and back, an empty chats.db.   H_NEXT=e8 links.py"""
from keep import *
RW = L
b = NEXT; f = F('links-' + b, 'c27'); rig = f.rig; env_ = rig.env; rig.env = lambda: dict(env_(), WORKSPACER_AGENT_SHIM='detach'); use(b); bad = []
PR = 'https://github.com/acme/shop/pull/%d'; TK = 'https://linear.app/acme/issue/SHOP-%d/x'
def ask_(s, mine, its): return say(s, text=lambda w: '\n'.join(['ask-' + w] + mine + ['SAY said-%s %s' % (w, its)]))
def links(s): return [(i['kind'], i.get('id') or i.get('linked', {}).get('id') or '?') for i in rig.items(s.id) if i['kind'] in ('pull_request', 'ticket', 'board', 'agent', 'link', 'file')]
def look(when):
    for s in ss:
        got = links(s); twice = sorted({x for x in got if got.count(x) > 1}); ws = [w for k, t in texts(rig, s.id) for w in words(k, t)]; ok = ws == s.chat and not twice; ok or bad.append((when, s.label))
        print('  %-4s %s %s: %d messages, links %s%s%s' % ('ok' if ok else 'BAD', when, s.label, len(ws), [x[1][-16:] for x in got], ', TWICE %s' % twice if twice else '', '' if ws == s.chat else ', WORDS %s should %s' % (ws, s.chat)), flush=True)
try:
    rig.start(); L.rig = rig; ss = [begin(f, 'tp', 'pty', False), begin(f, 'th', 'stream', False)]
    for n, s in enumerate(ss):
        ask_(s, ['see ' + PR % 7, 'and ' + TK % 1], 'done ' + PR % 8); ask_(s, ['again ' + PR % 7], 'yes ' + PR % 7 + ' ' + TK % 2); ask_(s, ['long ' + PR % 9] + LINES, 'ok')
        it = [dict(kind='board', id='b%d' % n, title='Load', revision=1, via='hub', by={'who': 'agent'}, link={'open': 'board', 'target': 'b%d' % n}), dict(kind='ticket', id='linear.app/acme/SHOP-3', key='SHOP-3', action='attached', via='hub', by={'who': 'user'}, link={'open': 'url', 'target': TK % 3})]
        print('  items', [rig.http('POST', '/sessions/%s/items' % s.id, {'items': it}) for _ in range(2)])
    look('said'); print('  e.g.', [i for i in rig.items(ss[0].id) if i['kind'] in ('pull_request', 'ticket')][:1]); rig.restart(); time.sleep(3); look('kill -9'); up(f); import_all(rig); look('a start, an import')
    for s in ss: ask_(s, ['once more ' + PR % 7], PR % 10)
    look('a message on'); L.rewind(ss[0], 2); ask_(ss[0], ['instead ' + PR % 11], 'ok ' + PR % 9); look('rewound, two taken back')
    k = S(rig, 'fk', 'stream'); k.sent = {}; k.chat = list(ss[1].chat); k.id = rig.bus('launch.fork', {'sessionId': ss[1].id})['sessionId']; rig.settled(k.id); f.add(k, 'fk'); ss.append(k); ask_(k, [PR % 12], PR % 7); look('forked')
    print('  search', {q: [f.N.get(h[0]) for h in search(rig, q)[0]] for q in ('shop#7', 'SHOP-3', 'Load')}); [f.kill(s) for s in ss]; up(f); rig.http('POST', '/chats/import'); import_all(rig); rig.cli('import-chats'); look('ended, a start, imports')
    if os.environ.get('H_BACK'):
        rig.stop(); use(os.environ['H_BACK']); rig.start(); import_all(rig); time.sleep(1); look('back on ' + os.environ['H_BACK'])
        for s in ss[:2]: on(f, s, False); f.kill(s)
        look('a message there'); rig.stop(); use(b); rig.start(); import_all(rig); time.sleep(1); look('on %s again' % b)
    for s in ss[:2]: on(f, s, False); f.kill(s)
    up(f); look('resumed'); rig.stop(); rig.drop_chats(); rig.start(); import_all(rig); time.sleep(2); look('empty chats.db'); panics(rig); say_(not bad, 'links ' + b, bad)
finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
