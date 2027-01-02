"""A subagent's chat with the same words again, a stopped chat opened and written to (its own provider), taken back since, deleted since, one character.
search_r2_ui_odd.py tui|native|next"""
from search_r2_ui_lib import *
import datetime
app_ = sys.argv[1]
if app_ == 'next': from search_ui_next import *
rig = (WebRig if app_ == 'next' else Rig)('r2ui-odd-' + app_ + ''.join(sys.argv[2:])); ui = None; ids = {}
T_ = lambda t: [{'type': 'text', 'text': t}]
class UiT:
    def __init__(s): s.t = T(rig, 150, 40); s.t.start()
    def look(s, q): s.t.look(q, 1.5); s.q = q; return '\n'.join(l[34:140].strip(' │') for l in s.t.list.splitlines()[2:12])
    def go(s, nth=0):
        for _ in range(nth): s.t.keys('Down', pause=.06)
        return s.t.go(2.5)
    def see(s): return '\n'.join(body(s.t.screen()))
    def whole(s): return trim(s.t.screen())
    def write(s, x): s.t.keys('i', pause=.4); s.t.type(x, .4); s.t.keys('Enter', pause=1)
    def again(s): s.t.close(); s.__init__()
    def save(s, n): s.t.save('odd-tui-' + n)
    def close(s): s.t.close()
class UiN:
    def __init__(s): s.t = App(rig, name='odd'); s.t.start()
    def type(s, q):
        if q.isascii(): s.t.type(q, .3)
        else: s.t.type(q, 1)
    def look(s, q): s.t.keys('Escape', pause=.2); s.t.keys('ctrl+k', pause=.5); s.type(q); time.sleep(2.2); return s.t.text('odd-native-list')
    def go(s, nth=0):
        for _ in range(nth): s.t.keys('Down', pause=.1)
        s.t.keys('Return', pause=3); return s.see()
    def see(s): return s.t.text(None, s.t.CHAT)
    def whole(s): return s.t.text()
    def write(s, x): s.t.keys('Escape', pause=.3); s.t.click(700, 880); s.type(x); s.t.keys('ctrl+Return', pause=1.5)
    def again(s): s.t.close(); s.__init__()
    def save(s, n): s.t.shot('odd-native-' + n)
    def close(s): s.t.close()
class UiW:
    def __init__(s): s.b = Browser(rig); s.p = N(s.b, init=WATCH)
    def look(s, q):
        s.p.hash('#/'); time.sleep(.3); s.p.hash('#/history'); time.sleep(.6); s.p.fill('.search input', q); time.sleep(1.8); return s.p.text('[data-found]')
    def go(s, nth=0): s.p.eval('document.querySelectorAll("[data-hit]")[arg].click()', nth); time.sleep(3); return s.see()
    def see(s): return '\n'.join(x[0] for x in s.p.eval('''const out=[]; const w=document.createTreeWalker(document.querySelector("[data-tx]")||document.body,NodeFilter.SHOW_TEXT); let n; while(n=w.nextNode()){ const r=document.createRange(); r.selectNodeContents(n); const b=r.getBoundingClientRect(); if(b.height && b.top>=40 && b.bottom<=800) out.push([n.textContent.slice(0,90)]); } return out'''))
    def whole(s): return s.p.text()
    def write(s, x): s.p.send(x); time.sleep(1)
    def again(s): s.b.close(); s.__init__()
    def save(s, n): s.p.shot('odd-next-' + n)
    def close(s): s.b.close()
one = lambda s: s.replace('\n', ' | ')
def go(name, f):
    try: f()
    except Exception as e: print('ERR', name, type(e).__name__, str(e)[:300], flush=True)
try:
    rig.start(); WHAT = sys.argv[2:] or ['kid', 'prov', 'back', 'gone', 'one']
    for k in ('sub',): os.makedirs(rig.project + '/' + k, exist_ok=True)
    c = json.load(open(rig.home + '/.claude.json')); c['projects'][rig.project + '/sub'] = {'hasTrustDialogAccepted': True}; json.dump(c, open(rig.home + '/.claude.json', 'w'))
    if 'kid' in WHAT:
        ids['sub'] = rig.launch('claude', 'CALL Agent {"description": "look about", "prompt": "SAY the child lemur reports", "subagent_type": "general-purpose"}\nSAY parent is done', cwd=rig.project + '/sub'); assert rig.has(ids['sub'], 'parent is done', 60)
        rig.settled(ids['sub']); rig.end(ids['sub']); kid = glob.glob(rig.home + '/.claude/projects/*/%s/subagents/*.jsonl' % ids['sub'])[0]; old = [json.loads(l) for l in open(kid)]; last = old[-1]['uuid']; KN = 300
        with open(kid, 'a') as f:
            for n in range(KN):
                back = KN - n; r = dict(next(x for x in old if x['type'] == 'assistant')); u = str(uuid.uuid4()); r.update(uuid=u, parentUuid=last, timestamp=(datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(seconds=n)).strftime('%Y-%m-%dT%H:%M:%S.%f')[:-3] + 'Z'); r['message'] = dict(r['message'], id='msg_k%d' % n, content=T_('check the marmot again' if back in (5, 90, 200) else 'kid words number%dx' % back)); f.write(json.dumps(r) + '\n'); last = u
    P = ['codex', 'copilot', 'acp', 'antigravity'] if 'prov' in WHAT else []
    for p_ in P: ids[p_] = rig.launch(p_, 'start\nSAY ready%s capybara' % p_)
    for p_ in P: print(p_, rig.has(ids[p_], 'ready' + p_, 60)); rig.settled(ids[p_]); rig.end(ids[p_])
    if 'back' in WHAT:
        ids['back'] = rig.launch('codex', 'ask0\nSAY reply0 plain')
        for n in range(1, 9): rig.settled(ids['back']); rig.say(ids['back'], 'ask%d\nSAY reply%d %s' % (n, n, 'tapir' if n in (2, 6) else 'plain')); rig.has(ids['back'], 'reply%d' % n, 20)
        rig.settled(ids['back'])
    if 'gone' in WHAT: ids['gone'] = rig.launch('codex', 'SAY doomed narwhal three'); rig.has(ids['gone'], 'doomed', 30); rig.settled(ids['gone']); rig.end(ids['gone'])
    if 'one' in WHAT:
        ids['one'] = rig.launch('codex', 'SAY begin'); rig.has(ids['one'], 'begin', 30)
        for x in ('猫 is here', 'party 🎉 time', 'a re\u2011run of it', 'I \u2764 it', 'ticket #1 open'): rig.settled(ids['one']); rig.say(ids['one'], 'SAY ' + x); rig.has(ids['one'], x[:6], 20)
        rig.settled(ids['one'])
    time.sleep(1); rig.http('GET', '/search?q=marmot'); o.until_indexed(rig, 30)
    if WHAT not in (['one'], ['back']): rig.restart(hard=False); time.sleep(3)
    ui = {'tui': UiT, 'native': UiN, 'next': UiW}[app_]()
    def kid_():
        h = [x for x in rig.http('GET', '/search?limit=100&q=marmot')[1]['results']]; print('engine', [(x.get('agent_id'), x['item']) for x in h])
        for nth in range(3): l = ui.look('marmot'); s = ui.go(nth); print('kid', nth, one(l)[:160] if not nth else '', '->', re.findall(r'number\s?\d+x|marmot', s)[:12], flush=True); ui.save('kid%d' % nth)
    def prov_():
        for p_ in P:
            ui.look('ready%s' % p_); s = ui.go(); ok = 'ready' + p_ in s; ui.save('prov-' + p_); ui.write('SAY goeson%s' % p_); got = rig.has(ids[p_], 'goeson' + p_, 40); r = rig.row(ids[p_]); print('prov', p_, 'opened', ok, 'goes on', got, r.get('provider'), r.get('mode'), [(x.get('provider'), x['session_id'] if 'session_id' in x else x.get('sessionId')) for x in (rig.http('GET', '/sessions')[1] or []) if isinstance(x, dict)][:0], '' if got else one(ui.whole())[-500:], flush=True); ui.save('prov2-' + p_)
    def back_():
        l = ui.look('tapir'); u = [i for i in rig.items(ids['back']) if 'ask5' in str(i.get('text'))][0]; print('revert', rig.bus('sessions.revert', {'sessionId': ids['back'], 'userMessageId': u.get('uuid') or u.get('message_id')})); time.sleep(1.5)
        hits = rig.http('GET', '/search?q=tapir')[1]['results']; print('left', len(hits), 'list', one(l)[:200]); s = ui.go(0); print('back: opened the taken back one ->', one(s)[:500]); print('   whole', one(ui.whole())[-500:]); ui.save('back')
    def gone_():
        l = ui.look('doomed'); rig.bus('sessions.forget', {'sessionId': ids['gone']}); time.sleep(.7); s = ui.go(); print('gone:', one(s)[:400], '// whole', one(ui.whole())[:900]); ui.save('gone')
    def one_():
        for q in ('猫', '🎉', 'a', '#1', 're-run', '❤️', '#', 'aa', '7'): l = ui.look(q); print('one', repr(q), '->', one(l)[:330] if app_ != 'native' else [x for x in l.splitlines() if re.search('Type at|Not said|Messages|begin|party|re.run|here|ticket|I .* it', x)][:8], flush=True); ui.save('one-%s' % '-'.join('%x' % ord(c) for c in q))
    for w in WHAT: go(w, globals()[w + '_'])
finally:
    if ui: ui.close()
    rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
