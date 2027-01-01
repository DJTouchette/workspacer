"""wks-tui, odd matches: running chat, messages that arrive, repeats next to each other, the very first message, subagent, deleted, too short.
Run: COV_ROOTS=.. python3 tui_odd.py <tag>"""
from al import *
tag = sys.argv[1]; good = []
def res(ok, *what): good.append(bool(ok)); print('ok  ' if ok else 'FAIL', *what, flush=True)
alone = {2000: 'the very old kiwi sentence', 1203: 'twin twin same', 1202: 'twin twin same', 1201: 'twin twin same', 1200: 'twin twin same', 800: 'first line\n\n- twin twin same\n- twin twin same again\n\n```\ntwin twin same\n```\nend of it'}
rig, ids = world('tui-odd-' + tag, {'alfa': texts('alfa', 2200, alone=alone), 'beta': texts('beta', 300)}, live=('codex',)); t = None
try:
    # a subagent's chat
    os.makedirs(rig.project + '/sub', exist_ok=True); c = json.load(open(rig.home + '/.claude.json')); c['projects'][rig.project + '/sub'] = {'hasTrustDialogAccepted': True}; json.dump(c, open(rig.home + '/.claude.json', 'w'))
    sub = rig.launch('claude', 'CALL Agent {"description": "look about", "prompt": "SAY the child lemur reports", "subagent_type": "general-purpose"}\nSAY parent is done', cwd=rig.project + '/sub'); rig.has(sub, 'parent is done', 60)
    live = ids['codex']
    for i in range(30): rig.settled(live); rig.say(live, 'ask%dz\nSAY tell%dz' % (i, i)); rig.has(live, 'tell%dz' % i, 20)
    time.sleep(6)
    t = T(rig, 150, 40); t.start()
    # 1 the very first message of a chat (the launch words)
    t.find('opening alfa'); b = t.go(3)[0]; res('opening alfa' in '\n'.join(b), 'very first message', [x for x in b if x][:5])
    t.find('opening alfa', 1, esc=False); b = t.go(3)[0]; res('opening alfa' in '\n'.join(b), 'very first message, second hit', [x for x in b if x][:5])
    # 2 twins next to each other
    hits = rig.bus('sessions.search', {'query': '"twin twin same"', 'limit': 50})['results']; its = rig.http('GET', '/sessions/%s/conversation?limit=5000' % ids['alfa'])[1]
    for i, h in enumerate(hits):
        k = its['item_ids'].index(h['item']); t.find('"twin twin same"', i); b = [x for x in t.go(2.5)[0] if x]
        print('    twin', i, 'item', k, repr(its['items'][k]['text'][:20]), 'is k=', len(its['items']) - k, '| shown', b[:8], flush=True)
    # 3 a running chat: matches while it streams
    rig.say(live, '\n'.join(['TOOL sleep 1'] * 14 + ['SAY stream is over']))
    for w in ('tell3z', 'ask20z', 'tell12z', 'tell3z'):
        t.find(w, 0, esc=w != 'ask20z'); s = t.go(.5, 2.5); res(any(w in x for x in s[1]), 'running chat', w, 'row', next((i for i, x in enumerate(s[1]) if w in x), None), 'mode', rig.row(live).get('mode'))
    # 4 one char
    for q in ('a', '#', 'é', '#1', 'a a', '"', '猫', '🎉', '❤'):
        t.find(q, wait=1); l = [x.strip() for x in t.list.splitlines()[2:14] if x.strip(' │┃')]; print('    short', repr(q), l[:5], flush=True)
    # 5 subagent
    t.find('child lemur'); print('    ', [x.strip()[:110] for x in t.list.splitlines()[3:7]])
    n = [i for i, h in enumerate(rig.bus('sessions.search', {'query': 'child lemur'})['results'])]
    for i in n: t.find('child lemur', i); b = t.go(2)[0]; res(any('child lemur' in x for x in b), 'subagent hit', i, [x for x in b if x][:5])
    # 6 messages arrive in an open chat that shows a match: must not move
    t.find('tell5z'); rig.settled(live, 60); before = t.go(2)[0]; rig.say(live, 'SAY arrives1z'); rig.has(live, 'arrives1z', 20); time.sleep(1.5); after = t.body()
    res(t.numbers(before, '') == t.numbers(after, '') and before[:10] == after[:10], 'view stays as a message arrives', before[:4], after[:4])
    # 7 deleted from an old result list: stopped, and one that was running and open in the list
    t.find('beta200q'); print('    listed', 'beta200q' in t.list); rig.bus('sessions.forget', {'sessionId': ids['beta']}); time.sleep(.5); t.go(2); print(trim(t.screen())[:200], '\n ...', trim(t.screen())[-300:]); res('deleted' in t.screen(), 'deleted, told')
    t.find('beta200q'); res('beta200q' not in '\n'.join(t.list.splitlines()[3:20]).replace('> beta200q', ''), 'not found any more', [x.strip() for x in t.list.splitlines()[2:8]])
    # a chat opened, read, left, then deleted, then opened from an old list
    t.find('alfa100q'); t.go(2); t.find('alfa1500q'); rig.bus('sessions.forget', {'sessionId': ids['alfa']}); time.sleep(.5); t.go(3); s = t.screen(); res('deleted' in s and 'alfa1500q' not in s, 'deleted after it was read', trim(s)[-300:])
    rig.settled(live); t.find('tell7z'); rig.end(live); rig.bus('sessions.forget', {'sessionId': live}); time.sleep(.5); t.go(3); s = t.screen(); res('tell7z' not in s and 'deleted' in s, 'deleted, was live in the list', trim(s)[-400:])
    print(tag, 'good', sum(good), 'of', len(good))
finally:
    if t: t.close()
    rig.close()
