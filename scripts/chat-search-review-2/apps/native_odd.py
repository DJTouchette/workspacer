"""wks-native, odd matches: repeats (each its own), first message, running chat, messages that arrive, subagent, short queries, deleted from an old list. Screens are saved as no-<tag>-*.png.
Run: COV_ROOTS=.. python3 native_odd.py <tag>"""
from al import *
tag = sys.argv[1]; good = []
def res(ok, *what): good.append(bool(ok)); print('ok  ' if ok else 'FAIL', *what, flush=True)
alone = {1203: 'twin twin same', 1202: 'twin twin same', 1201: 'twin twin same', 1200: 'twin twin same'}
rig, ids = world('native-odd-' + tag, {'alfa': texts('alfa', 2600, alone=alone), 'beta': texts('beta', 300), 'gama': texts('gama', 300)}, live=('codex',)); app = App(rig, name='odd' + tag); live = ids['codex']
def chat(name): return [l for l in app.text('no-%s-%s' % (tag, name), app.CHAT).splitlines() if len(l) > 3]
try:
    c = json.load(open(rig.home + '/.claude.json')); os.makedirs(rig.project + '/sub'); c['projects'][rig.project + '/sub'] = {'hasTrustDialogAccepted': True}; json.dump(c, open(rig.home + '/.claude.json', 'w'))
    sub = rig.launch('claude', 'CALL Agent {"description": "look about", "prompt": "SAY the child lemur reports", "subagent_type": "general-purpose"}\nSAY parent is done', cwd=rig.project + '/sub'); rig.has(sub, 'parent is done', 60)
    for i in range(25): rig.settled(live); rig.say(live, 'ask%dz\nSAY tell%dz' % (i, i)); rig.has(live, 'tell%dz' % i, 20)
    app.start()
    for q in ('a', '#1', 'a a', '猫', '"'):
        app.keys('Escape', pause=.2); app.keys('ctrl+k', pause=.5); subprocess.run(['xdotool', 'type', '--delay', '30', q], env=app.env); time.sleep(1.5); s = app.text('no-%s-short-%d' % (tag, ord(q[0]) + len(q)), (317, 225, 620, 400)); print('    short', repr(q), s.replace('\n', ' | ')[:300], flush=True)
    for q in ('rerun otter', '"twin twin same"'):
        hits = rig.bus('sessions.search', {'query': q, 'limit': 30})['results']
        for i, h in enumerate(hits):
            its = rig.http('GET', '/sessions/%s/conversation?limit=5000' % h['session_id'])[1]; k = its['item_ids'].index(h['item']); app.find(q, esc=i % 2 == 0, down=i); app.keys('Return', pause=4); print('    ', q, i, 'item+next', [x['text'] for x in its['items'][k:k + 3]], '| shown', chat('same%s%d' % (q[1:4], i))[:9], flush=True)
    app.find('opening alfa'); app.keys('Return', pause=4); s = chat('first'); res(any('opening alfa' in x for x in s[2:]), 'first message', s[:8])
    rig.say(live, '\n'.join(['TOOL sleep 1'] * 25 + ['SAY stream is over']))
    for w in ('tell3z', 'ask20z', 'tell3z'): app.find(w); app.keys('Return', pause=2.5); s = chat('run-' + w); res(sum(w[:-1] in x for x in s) > 1, 'running chat', w, rig.row(live)['mode'], s[:7])
    rig.settled(live, 60); time.sleep(1); app.find('tell5z'); app.keys('Return', pause=3); s1 = chat('before'); rig.say(live, 'SAY arrives1z'); rig.has(live, 'arrives1z', 20); time.sleep(2); s2 = chat('after'); res(s1[2:6] == s2[2:6], 'stays as a message arrives', s1[:6], s2[:6])
    n = len(rig.bus('sessions.search', {'query': 'child lemur'})['results'])
    for i in range(n): app.find('child lemur', down=i); print('    sub list', app.list.replace('\n', ' | ')[-400:]); app.keys('Return', pause=3.5); s = chat('sub%d' % i); res(sum('child lemur' in x for x in s) > 0, 'subagent', i, s[:8])
    for c, read in (('beta', False), ('gama', True)):
        if read: app.find(c + '100q'); app.keys('Return', pause=2)
        app.find(c + '200q'); rig.bus('sessions.forget', {'sessionId': ids[c]}); time.sleep(.5); app.keys('Return', pause=3); s = chat('deleted-' + c); res(any('deleted' in x for x in s), 'deleted', c, 'read before', read, s[:12])
    rig.restart(hard=False); time.sleep(6)
    app.find('alfa200q'); rig.bus('sessions.forget', {'sessionId': ids['alfa']}); time.sleep(.5); app.keys('Return', pause=3); s = chat('deleted-alfa'); res(any('deleted' in x for x in s), 'deleted after a hub restart', s[:12])
    print(tag, 'good', sum(good), 'of', len(good))
finally: app.close(); rig.close()
