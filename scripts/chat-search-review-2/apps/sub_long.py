"""A match in a subagent's chat (900 messages, one text said 3 times), opened in wks-tui, wks-native and /m-next; from the list, twice, and after another chat.
Run: COV_ROOTS=.. STEP=.3 python3 sub_long.py tui|native|next"""
import urllib.parse
from al import *; from search_ui_next import *
which = sys.argv[1]; good = []
def res(ok, *what): good.append(bool(ok)); print('ok  ' if ok else 'FAIL', *what, flush=True)
rig, ids = world('sub-' + which, {'alfa': texts('alfa', 500)}, cls=WebRig, live=()); ui = b = None
try:
    main = glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % ids['alfa'])[0]; kid = main[:-6] + '/subagents/agent-a1b2c3.jsonl'; os.makedirs(os.path.dirname(kid))
    base = [json.loads(l) for l in open(main)]; base = next(r for r in base if r.get('type') == 'user'); last = None; now = datetime.datetime.now(datetime.timezone.utc)
    with open(kid, 'w') as f:
        for i, (who, text) in enumerate(texts('kid', 900, same=(50, 450, 451))):
            u = str(uuid.uuid4()); r = {k: base[k] for k in ('cwd', 'sessionId', 'version', 'userType') if k in base}; r.update(isSidechain=True, agentId='a1b2c3', parentUuid=last, uuid=u, type=who, timestamp=(now + datetime.timedelta(seconds=3 * i)).strftime('%Y-%m-%dT%H:%M:%S.%f')[:-3] + 'Z')
            r['message'] = {'role': 'user', 'content': text} if who == 'user' else {'id': 'msg_' + u[:12], 'type': 'message', 'role': 'assistant', 'model': 'claude-sonnet-4-6', 'content': [{'type': 'text', 'text': text}], 'stop_reason': 'end_turn', 'usage': {'input_tokens': 1, 'output_tokens': 1}}
            f.write(json.dumps(r) + '\n'); last = u
    time.sleep(1); rig.http('GET', '/search?q=kid'); o.until_indexed(rig, 30)
    until(lambda: rig.bus('sessions.search', {'query': 'kid900q'})['results'], 15)
    print([(h.get('agent_id'), h['snippet']) for h in rig.bus('sessions.search', {'query': 'kid900q'})['results']])
    if which == 'next': b = Browser(rig); ui = N(b, init=WATCH)
    else: ui = T(rig, 150, 40) if which == 'tui' else App(rig, name='sub'); ui.start()
    for q in ('kid899q', 'kid900q', 'kid10q', 'alfa300q'.replace('300', '309'), 'kid600q', 'kid449q'):
        k = int(re.findall(r'\d+', q)[0]); tag = q[:-len('%dq' % k)]
        if which == 'next': h = ui.search(q); g = ui.land(0, 10); time.sleep(1); res(g[0] and q in g[0][0][0], q, len(h), g)
        elif which == 'tui': ui.find(q); s = ui.go(1, 4); res(q in '\n'.join(s[1]), q, ui.numbers(s[1])[:3], trim(ui.screen())[:0] )
        else: ui.find(q); ui.keys('Return', pause=6); s = ui.text('sub-' + q, ui.CHAT); res(len(set(re.findall(tag + r'\s?(\d+)', s)) & {str(k - 1), str(k - 2), str(k)}) > 1, q, re.findall(tag + r'\s?\d+', s)[:6])
    hits = [h for h in rig.bus('sessions.search', {'query': 'rerun otter', 'limit': 50})['results']]
    print([(h.get('agent_id'), h['item']) for h in hits])
    for i, h in enumerate(hits):
        if not h.get('agent_id'): continue
        want = {900 - 50 + 1: 'kid49q', 451: 'kid449q', 450: 'kid449q'}.get(h['item'])
        if which == 'next': ui.search('rerun otter'); g = ui.land(i, 10); time.sleep(1); s = ui.eval("const e=[...document.querySelectorAll('[data-tx] *')].filter(e=>!e.children.length&&e.textContent.trim()).map(e=>[e.textContent.trim().slice(0,30), Math.round(e.getBoundingClientRect().top)]).filter(x=>x[1]>=arg-2&&x[1]<800); return e.map(x=>x[0]).slice(0,6)", g[0][0][1] if g[0] else 0); res(want and want in ' '.join(s), 'otter', i, h['item'], 'want next', want, s)
        elif which == 'tui': ui.find('rerun otter', i); s = ui.go(3)[0]; res(want in ui.numbers(s)[:1], 'otter', i, h['item'], 'want next', want, [x for x in s if x and '───' not in x and 'T:term' not in x][:9])
        else: ui.find('rerun otter', down=i); ui.keys('Return', pause=6); s = ui.text('sub-otter%d' % i, ui.CHAT); res(want[:-1] in re.sub(r'kid ', 'kid', s), 'otter', i, h['item'], 'want next', want, s.splitlines()[2:9])
    print(which, 'good', sum(good), 'of', len(good))
finally:
    if b: b.close()
    elif ui: ui.close()
    rig.close()
