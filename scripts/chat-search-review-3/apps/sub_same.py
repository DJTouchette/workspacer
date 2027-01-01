"""Subagents' chats with the same words: next to each other, in the same second, without times, 2,600 long; each match must open its own. Desktop: find next/previous too.
Run: COV_ROOTS=.. python3 sub_same.py tui|native|next <tag>"""
import urllib.parse
from al import *; from search_ui_next import *
which, tag = sys.argv[1:3]; good = []
def res(ok, *what): good.append(bool(ok)); print('ok  ' if ok else 'FAIL', *what, flush=True)
rig, ids = world('same-%s-%s' % (which, tag), {'alfa': texts('alfa', 300)}, cls=WebRig, live=()); ui = b = None
main = glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % ids['alfa'])[0]; base = next(r for r in map(json.loads, open(main)) if r.get('type') == 'user')
SAMEK = {'kida': (900, (50, 450, 451), 3), 'kidb': (600, (300, 301, 302), 0), 'kide': (600, (300, 301, 302), .3), 'kidc': (600, (20, 21, 400), None), 'kidd': (2600, (100, 1300, 2500), .1)}   # length, where the words are, seconds between
WORDS = {'kide': 'quick gibbons jump', 'kida': 'please rerun otters', 'kidb': 'again the lemurs sleep', 'kidc': 'no clock badgers here', 'kidd': 'far herons call'}
def kid(name, n, same, step):
    path = main[:-6] + '/subagents/agent-%s.jsonl' % name; os.makedirs(os.path.dirname(path), exist_ok=True); last = None; now = datetime.datetime.now(datetime.timezone.utc)
    with open(path, 'w') as f:
        for i in range(n):
            k = n - i; who = 'user' if i % 2 == 0 else 'assistant'; text = WORDS[name] if k in same else '%s%dq is filler' % (name, k); u = str(uuid.uuid4())
            r = {x: base[x] for x in ('cwd', 'sessionId', 'version', 'userType') if x in base}; r.update(isSidechain=True, agentId=name, parentUuid=last, uuid=u, type=who)
            if step is not None: r['timestamp'] = (now + datetime.timedelta(seconds=step * i)).strftime('%Y-%m-%dT%H:%M:%S.%f')[:-3] + 'Z'
            r['message'] = {'role': 'user', 'content': text} if who == 'user' else {'id': 'msg_' + u[:12], 'type': 'message', 'role': 'assistant', 'model': 'claude-sonnet-4-6', 'content': [{'type': 'text', 'text': text}], 'stop_reason': 'end_turn', 'usage': {'input_tokens': 1, 'output_tokens': 1}}
            f.write(json.dumps(r) + '\n'); last = u
try:
    for n, v in SAMEK.items(): kid(n, *v)
    time.sleep(1); rig.http('GET', '/search?q=kida'); o.until_indexed(rig, 40); t0 = time.time(); ok_ = until(lambda: all(rig.bus('sessions.search', {'query': WORDS[w]})['results'] for w in WORDS), 20); print('all found', bool(ok_), 'after', round(time.time() - t0, 1), [(w, len(r['results']), r.get('incomplete')) for w in WORDS for r in [rig.bus('sessions.search', {'query': WORDS[w]})]])
    if which == 'next': b = Browser(rig); ui = N(b, init=WATCH)
    else: ui = T(rig, 150, 40) if which == 'tui' else App(rig, name='same'); ui.start()
    for name in os.environ.get('ONLY', ' '.join(WORDS)).split():
        n, same, step = SAMEK[name]; hits = rig.bus('sessions.search', {'query': WORDS[name], 'limit': 50})['results']; r = rig.http('GET', '/sessions/%s/subagents/%s/conversation?limit=5000' % (ids['alfa'], name))[1]
        print('   ', name, 'hits', [(h['item'], h['kind'], (h.get('timestamp') or '-')[-13:]) for h in hits], 'the read names items', bool(r.get('item_ids')))
        for i, h in sorted(enumerate(hits), key=lambda x: x[0] % 2):
            k = n + 1 - h['item']; run = 1
            while k - run in same: run += 1
            want = ['%s%dq' % (name, k - run)]; before = '%s%dq' % (name, k + 1)   # the first filler after it; what is right before it
            if which == 'next':
                ui.search(WORDS[name]); g = ui.land(i, 10); time.sleep(1); y = g[0][0][1] if g[0] else 0
                s = ui.eval("return [...document.querySelectorAll('[data-tx] *')].filter(e=>!e.children.length&&e.textContent.trim()).map(e=>[e.textContent.trim().slice(0,40), Math.round(e.getBoundingClientRect().top)]).filter(x=>x[1]>=arg-2&&x[1]<800).map(x=>x[0])", y)
            elif which == 'tui': ui.find('"%s"' % WORDS[name], i, esc=i % 2 == 0); s = [x for x in ui.go(3)[0] if x]
            else: ui.find(WORDS[name], down=i); ui.keys('Return', pause=6); bar = ui.text('ss-%s-%s%d' % (tag, name, i), ui.CHAT); s = ui.text(None, (325, 145, 925, 640)).splitlines()
            t = ' '.join(s); first = re.findall(r'%s\s?(\d+)' % name, t)[:1]; words = WORDS[name].split()[-1][:5]; count = sum(words in x for x in s)
            notes = g[2] if which == 'next' else ''; pos = re.findall(r'(\d+) ?[o0]f ?(\d+)', bar) if which == 'native' else ''
            res(first == [str(k - run)] and count == run, name, 'hit', i, 'k', k, 'want', run, 'times the words, then', k - run, '| got', count, first, pos, notes)
            if which == 'native' and i == 0:
                ui.keys('Return', pause=3); a = ui.text(None, ui.CHAT); ui.keys('shift+Return', pause=3); c = ui.text('ss-%s-%s-prev' % (tag, name), ui.CHAT); f = lambda t: (re.findall(r'(\d+) ?[o0]f ?(\d+)', t), re.findall(r'%s\s?(\d+)' % name, t)[1:3]); print('    find bar: Enter ->', f(a), 'shift+Enter ->', f(c), flush=True)
    print(which, tag, 'good', sum(good), 'of', len(good))
finally:
    if b: b.close()
    elif ui: ui.close()
    rig.close()
