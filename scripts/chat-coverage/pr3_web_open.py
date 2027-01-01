#!/usr/bin/env python3
"""/m-next left open over engine kills against the same chat loaded anew, and
both against how it read live. pr3_web_open.py <part> <provider>
  rich    failed command, long output, edit, several lines, quotes: live, killed, stopped, files gone
  sub     a subagent's chat, its page left open: running, killed, done, files gone
  cuts    engine killed at five moments of an answer, page left open
  misses  killed twelve times in an answer that ends while the engine is down, page left open (N6); `misses codex pty` in a terminal
  revert  a turn taken back while the page is open (Codex)
  far     over 500 items, scrolled up past the loaded ones, over a kill
  import  History and an open chat while 40 old sessions are saved from their files, the row and its retry"""
from web_lib import *
import difflib

what, provider = sys.argv[1], sys.argv[2]
rig = WebRig('open-%s-%s' % (what, provider)); out = Results('open-%s-%s' % (what, provider))
c = lambda phase, name, run: out.check(provider, phase, name, run)
OWN = ('.claude/projects', '.codex/sessions', '.codex/archived_sessions')


def lose_files():
    for own in OWN: shutil.rmtree(rig.home + '/' + own, ignore_errors=True)


def plain(text):
    """Without what tells the time."""
    return re.sub(r'(Worked for|Took) [\dhmrsecin ]+', r'\1 T', re.sub(r'\b(now|\d+ ?(s|m|min|h)( ago)?|yesterday|\d+:\d\d\s[AP]M)\b', 'T', text))


def same(a, b):
    a, b = plain(a).split('\n'), plain(b).split('\n')
    return a == b, '\n'.join(l for l in difflib.unified_diff(a, b, 'before', 'now', n=0, lineterm=''))[:1400]


def whole_tx(n):
    time.sleep(0.8); n.expand(); time.sleep(0.4); n.expand(); return n.tx()


def fresh(b, id, sees):
    n = Next(b, 'fresh'); n.chat(id); n.shows(sees, 20, '[data-tx]'); n.pull_older(40); t = whole_tx(n); return n, t


def rich(b):
    F = rig.project + '/notes.txt'; open(F, 'w').write('one\ntwo\nthree\n')
    for a in (['add', '.'], ['commit', '-qm', 'n']): subprocess.run(['git', *a], cwd=rig.project, check=True)
    edit = {'claude': ['CALL Read ' + json.dumps({'file_path': F}), 'CALL Edit ' + json.dumps({'file_path': F, 'old_string': 'two', 'new_string': 'TWO\nTWO-B'})],
            'codex': ['CALL exec_command ' + json.dumps({'cmd': "apply_patch <<'EOF'\n*** Begin Patch\n*** Update File: notes.txt\n@@\n one\n-two\n+TWO\n+TWO-B\n three\n*** End Patch\nEOF"})]}[provider]
    png = rig.project + '/pic.png'; import base64; open(png, 'wb').write(base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=='))
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    n = Next(b, 'open'); n.chat(id)
    turns = ['question-2-mango\nTOOL echo bad-fig >&2; exit 3\nSAY answer-2-kiwi', 'question-3-mango\nTOOL seq 1 30000\nSAY answer-3-kiwi',
             'question-4-mango\n%s\nSAY answer-4-kiwi' % '\n'.join(edit), '> a quote\n> of two\n\nquestion-5-mango <b>x</b> & `y`\n\n```js\nlet a = 1;\n\n  b();\n```\n- item\nsee session:%s and @notes.txt\nSAY answer-5-kiwi' % id,
             '[Image: %s]\nquestion-6-mango\nSAY # Head\nSAY \nSAY | a | b |\nSAY |---|---|\nSAY | 1 | 2 |\nSAY \nSAY answer-6-kiwi with `code` and **bold**' % png,
             'question-7-mango\nTOOL echo one-date; sleep 1\nTOOL echo two-date\nSAY answer-7-kiwi']
    for i, t in enumerate(turns, 2):
        if i % 2: n.send(t)
        else: rig.say(id, t)
        if not rig.has(id, 'answer-%d-kiwi' % i): print('     no answer', i, rig.chat(id)[-2:])
        rig.settled(id)
    time.sleep(3); live = whole_tx(n); n.shot(provider + '-rich-live'); open(SHOTS + '/%s-rich-live.txt' % provider, 'w').write(live)
    m, t = fresh(b, id, 'answer-7-kiwi'); c('running', 'loaded anew reads as live', lambda: same(live, t)); m.close()
    def look(phase):
        time.sleep(17); c(phase, 'left open reads as live', lambda: same(live, whole_tx(n)))
        m, t = fresh(b, id, 'answer-7-kiwi'); c(phase, 'loaded anew reads as live', lambda: same(live, t)); m.shot('%s-rich-%s' % (provider, phase)); open(SHOTS + '/%s-rich-%s.txt' % (provider, phase), 'w').write(t)
        c(phase, 'no page errors', lambda: (not [x for x in n.said() + m.said() if 'pageerror' in x], n.said())); m.close()
    rig.restart(); rig.settled(id); look('killed+up')
    rig.end(id); time.sleep(1); look('stopped')
    rig.kill(); lose_files(); rig.start(); look('files gone')
    def find():
        m = Next(b, 'h'); m.hash('#/history'); time.sleep(1); m.fill('input[type=search]', 'bad-fig')
        if not m.wait('return !!document.querySelector("[data-hit]")', 15): return False, m.text()
        m.click('[data-hit]'); ok = m.shows('question-2-mango', 15, '[data-tx]'); time.sleep(1); m.shot(provider + '-rich-hit')
        mark = m.eval("const s = document.querySelector('[data-scroll]').getBoundingClientRect(); const e = [...document.querySelectorAll('[data-tx] *')].find((x) => !x.children.length && /question-2-mango|bad-fig/.test(x.textContent)); if (!e) return 'none'; const r = e.getBoundingClientRect(); return r.bottom > s.top && r.top < s.bottom")
        return ok and mark is True, 'shown %s, in view %s: %s' % (ok, mark, m.text('[data-dock]'))
    c('files gone', 'a search hit opens at the place', find)
    n.send(ask(8)); c('files gone', 'a message to it: what happens', lambda: (rig.has(id, 'answer-8-kiwi', 40), n.text('#notice') + str(rig.chat(id)[-2:])))
    time.sleep(2); c('files gone', 'then: the page has old and new', lambda: holds(n.tx(), 'question-1-mango', 'question-7-mango', 'question-8-mango')); n.shot(provider + '-rich-after-resume')


def sub(b):
    P = 'inner-question-lemon\nTOOL echo $((70+7))-date\nTOOL echo bad-fig >&2; exit 3\nSLOW 25\nSAY %s inner-answer-pear' % ' '.join('ii%02d' % i for i in range(40))
    call = {'claude': 'CALL Agent ' + json.dumps({'description': 'Look around', 'prompt': P, 'subagent_type': 'general-purpose', 'run_in_background': False}), 'codex': 'OWN\nCALL spawn_agent ' + json.dumps({'message': P})}[provider]   # OWN: agents_model.py
    id = rig.launch(provider, 'question-1-mango\n%s\nSAY answer-1-kiwi' % call)
    def kids(): return rig.bus('sessions.snapshot', {'sessionId': id}).get('subagents') or []
    end = time.time() + 40
    while not kids() and time.time() < end: time.sleep(0.3)
    kid = kids()[0]['id']; print('     ', kids())
    p, n = Next(b, 'parent'), Next(b, 'child'); p.chat(id); n.hash('#/s/%s/a/%s' % (id, kid))
    def said(t): t = t.split('bad-fig\n')[-1]; return [w for w in ['ii%02d' % i for i in range(40)] if t.count(w) != 1]   # the answer, below the calls
    c('running', "left open: the child's chat shows", lambda: (n.shows('77-date', 1, '[data-tx]') or (n.shows('inner-question-lemon', 15, '[data-tx]') and (time.sleep(2), n.expand(), time.sleep(.3), '77-date' in n.tx())[-1]), n.text()[:600]))
    grown = [];
    for _ in range(8): grown.append(len(n.tx())); time.sleep(1)
    print('     grows:', grown, '|', n.text('[data-line]').replace('\n', ' ')); n.shot(provider + '-sub-running')
    rig.restart(); time.sleep(6); n.expand(); c('killed in its answer', 'left open: the chat is there', lambda: (holds(n.tx(), 'inner-question-lemon', '77-date')[0] and bool(kids()), n.text()[:500] + str(kids())))
    print('     status', kids(), n.text('[data-line]').replace('\n', ' '))
    rig.has(id, 'answer-1-kiwi', 90); end = time.time() + 60
    while time.time() < end and json.dumps(rig.bus('sessions.subagentConversation', {'sessionId': id, 'agentId': kid})).count('inner-answer-pear') < 2: time.sleep(1)
    rig.settled(id); time.sleep(13)
    def good(t): return (t.count('inner-answer-pear') >= 1 and '77-date' in t and not said(t), 'pear %d, words off %s: %s' % (t.count('inner-answer-pear'), said(t)[:5], t[-500:]))
    live = [None]
    def look(phase):
        c(phase, 'the row names the subagent, once', lambda: (len(kids()) == 1, kids())); print('     ', phase, json.dumps(kids())[:400], '|', n.text('[data-line]').replace('\n', ' '))
        c(phase, 'left open: whole, once', lambda: good(whole_tx(n)))
        m = Next(b, 'f'); m.hash('#/s/%s/a/%s' % (id, kid)); m.shows('inner-answer-pear', 10, '[data-tx]'); t = whole_tx(m); m.shot('%s-sub-%s' % (provider, phase)); c(phase, 'loaded anew: whole, once', lambda: good(t))
        if live[0]: c(phase, 'reads as when it ended', lambda: same(live[0], t))
        live[0] = live[0] or t
        m.hash('#/'); time.sleep(.5); m.chat(id); m.shows('answer-1-kiwi', 15, '[data-tx]'); m.expand(); time.sleep(.4); c(phase, 'its card in the parent opens it', lambda: (bool(m.eval("const e = document.querySelector('[data-child-open]'); if (e) e.click(); return !!e")) and m.shows('inner-question-lemon', 10, '[data-tx]') and '/a/' in m.eval('return location.hash'), m.text()[:600])); m.close()
        c(phase, "the parent's page has no word of the child", lambda: (p.expand(), 'SAY ii' not in p.tx().split('answer-1-kiwi')[-1] and p.tx().count('ii39') < 2, p.tx()[-600:])[1:])
    look('done'); rig.restart(); rig.settled(id); time.sleep(11); look('killed+up'); rig.end(id); time.sleep(11); look('stopped')
    rig.kill(); lose_files(); rig.start(); time.sleep(11); look('files gone')


def cuts(b):
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id); n = Next(b, 'open'); n.chat(id)
    for i, (at, away) in enumerate(((1.3, 0), (3.1, 0), (5.2, 3), (7.4, 9), (2.6, 1)), 2):
        words = ['w%d%02d' % (i, k) for k in range(40)]; n.send('question-%d-mango\nTOOL echo $((40+%d))-lime\nSLOW 8\nSAY %s answer-%d-kiwi' % (i, i, ' '.join(words), i)); time.sleep(at)
        rig.kill(); time.sleep(0.5); held = [w for w in words if n.tx().split('SAY ' + words[0])[-1].count(w)]; time.sleep(away); rig.start(); rig.has(id, 'answer-%d-kiwi' % i, 60); rig.settled(id); time.sleep(3)
        def seen(t): t = t.split('question-%d-mango' % i)[-1]; off = [w for w in words if t.count(w) != 2]; return not off, 'off %s' % [(w, t.count(w)) for w in off][:10]
        c('kill %d at %.1f s, %d s away' % (i - 1, at, away), 'left open: whole after 3 s', lambda: seen(n.tx())); time.sleep(16)
        c('kill %d at %.1f s, %d s away' % (i - 1, at, away), 'left open: whole after 20 s', lambda: seen(n.tx())); n.shot('%s-cuts-%d' % (provider, i))
        m, t = fresh(b, id, 'answer-%d-kiwi' % i); c('kill %d at %.1f s, %d s away' % (i - 1, at, away), 'loaded anew: whole', lambda: seen(t)); c('kill %d' % (i - 1), 'left open reads as loaded anew', lambda: same(t, whole_tx(n))); m.close()


def misses(b):
    more = {'transport': 'pty'} if 'pty' in sys.argv else {}
    """N6: the seq after the restart is the one the page held, so it never asks for the end of the answer."""
    id = rig.launch(provider, ask(1), **more); rig.has(id, 'answer-1-kiwi'); rig.settled(id); n = Next(b, 'open'); n.chat(id); bad = []
    seq = lambda: (lambda r: (r.get('seq'), r.get('epoch')))(rig.http('GET', '/sessions/%s/conversation?limit=1' % id)[1])
    for i in range(2, 14):
        words = ['w%02d%02d' % (i, k) for k in range(40)]; n.send('question-%d-mango\nSLOW 8\nSAY %s answer-%d-kiwi' % (i, ' '.join(words), i)); time.sleep(2.5 + i * 0.17); was = seq()
        rig.kill(); time.sleep(8); rig.start(); rig.has(id, 'answer-%d-kiwi' % i, 60); rig.settled(id); time.sleep(19)
        t = n.tx().split('question-%d-mango' % i)[-1]; lost = [w for w in words if t.count(w) != 2]; bad += [i] if lost else []
        print('     kill %d: seq %s, then %s; words missing on the open page: %d' % (i - 1, was, seq(), len(lost)), flush=True)
        if lost: n.shot('%s-misses-%d' % (provider, i))
        if len(bad) == 2: break
    c('killed in an answer, 8 s away', 'left open: whole after every kill (up to 12)', lambda: (not bad, 'short after kills %s' % [i - 1 for i in bad]))
    if lost:   # the last one: no later restart has made the page read anew
        rig.say(id, ask(20)); rig.has(id, 'answer-20-kiwi'); rig.settled(id); time.sleep(3)
        part = lambda: n.tx().split('question-%d-mango' % i)[1].split('question-20-mango')[0].count(words[-1]) == 2
        c('a turn later', 'the page healed by itself', lambda: (part(), n.tx()[-500:])); n.hash('#/'); time.sleep(2); n.chat(id); time.sleep(4); c('closed and opened', 'the page healed by itself', part)
        n.reload(); time.sleep(3); n.chat(id); n.shows('answer-20-kiwi', 15, '[data-tx]'); c('page reloaded', 'whole', part)


def revert(b):
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id); n = Next(b, 'open'); n.chat(id)
    for i in (2, 3): rig.say(id, ask(i)); rig.has(id, 'answer-%d-kiwi' % i); rig.settled(id)
    n.shows('answer-3-kiwi', 10, '[data-tx]'); u = [i for i in rig.items(id) if i['kind'] == 'user_message'][2]
    try: print('     revert:', rig.bus('sessions.revert', {'sessionId': id, 'userMessageId': u.get('uuid') or u.get('message_id')}))
    except Exception as e: print('     revert:', e); return
    time.sleep(18); c('reverted', 'left open: turn 3 is gone', lambda: ('question-3-mango' not in n.tx(), n.tx()[-400:])); n.shot(provider + '-revert-open')
    rig.say(id, ask(4)); rig.has(id, 'answer-4-kiwi'); rig.settled(id); time.sleep(17)
    def chat(t): return ('question-3-mango' not in t and 'question-2-mango' in t and t.count('answer-4-kiwi') == 2, t)
    c('a turn later', 'left open: 1 2 4', lambda: chat(n.tx())); m, t = fresh(b, id, 'answer-4-kiwi'); c('a turn later', 'loaded anew: 1 2 4', lambda: chat(t)); m.close()
    rig.restart(); rig.settled(id); time.sleep(17); c('killed+up', 'left open: 1 2 4', lambda: chat(n.tx())); m, t = fresh(b, id, 'answer-4-kiwi'); c('killed+up', 'loaded anew: 1 2 4', lambda: chat(t)); m.close()


def every_tool(n, times):
    """A click draws its block anew, so one row of each block at a time."""
    for _ in range(times + 3): n.expand()


def far(b):
    turns, tools = 9, 40
    text = lambda n: 'question-%d-mango\n%s\nSAY answer-%d-kiwi' % (n, '\n'.join('TOOL echo $((%d*1000+%d))-lime' % (n, i) for i in range(tools)), n)
    id = rig.launch(provider, text(1)); rig.has(id, 'answer-1-kiwi', 200); rig.settled(id)
    for i in range(2, turns + 1): rig.say(id, text(i)); rig.has(id, 'answer-%d-kiwi' % i, 200); rig.settled(id)
    print('     items', len(rig.items(id)), flush=True); n = Next(b, 'open'); n.chat(id); n.shows('answer-9-kiwi', 20, '[data-tx]')
    up = '''let k = 0; while (k < 30 && !(await page.evaluate((w) => document.querySelector('[data-tx]').innerText.includes(w), word))) { await page.evaluate(() => { const s = document.querySelector('[data-scroll]'); s.dispatchEvent(new Event('wheel')); s.scrollTop = 0; s.dispatchEvent(new Event('scroll')); }); await sleep(250); k++; } return k'''
    print('     steps to turn 5:', n.node(up, word='question-5-mango')); rig.restart(); rig.settled(id); time.sleep(5)
    print('     steps to turn 1:', n.node(up, word='question-1-mango')); n.shot(provider + '-far')
    c('killed+up', 'left open: scrolled on up, every message once', lambda: whole(n.tx(), turns))
    every_tool(n, tools); limes = ['%d-lime' % (i * 1000 + k) for i in range(1, turns + 1) for k in range(tools)]; t = n.tx(); bad = [l for l in limes if t.count(l) != 1]
    c('killed+up', 'left open: every output once', lambda: (not bad, '%d off: %s' % (len(bad), bad[:8])))
    rig.end(id); rig.kill(); lose_files(); rig.start(); m = Next(b, 'm'); m.chat(id); m.shows('answer-9-kiwi', 20, '[data-tx]'); m.node(up, word='question-1-mango'); every_tool(m, tools); t = m.tx(); bad = [l for l in limes if t.count(l) != 1]
    c('files gone', 'loaded anew: every message and output once', lambda: (whole(t, turns)[0] and not bad, (whole(t, turns), len(bad), bad[:8])))


def importing(b):
    """Old sessions: made, then chats.db is taken away so that they are saved anew from their files."""
    ids = []
    for i in range(12):
        id = rig.launch(provider, 'question-%d-old\nTOOL echo $((40+%d))-lime\nSAY answer-%d-kiwi' % (i, i, i)); ids.append(id)
    for i, id in enumerate(ids): rig.has(id, 'answer-%d-kiwi' % i, 90); rig.settled(id); rig.end(id)
    big = ids[0]; rig.stop()
    for f in ('', '-wal', '-shm'):
        if os.path.exists(rig.root + '/data/chats.db' + f): os.remove(rig.root + '/data/chats.db' + f)
    paths = {id: [p for p in __import__('glob').glob(rig.home + ('/.claude/projects/**/*.jsonl' if provider == 'claude' else '/.codex/sessions/**/*.jsonl'), recursive=True) if ('"question-%d-old' % i) in open(p).read() or ('question-%d-old' % i) in open(p).read()] for i, id in enumerate(ids)}
    print('     files', {k[:6]: len(v) for k, v in paths.items()})
    gone = paths[ids[3]] + paths[ids[4]]
    for p in gone: os.rename(p, p + '.away')
    copies = rig.root + '/data/transcripts'; os.path.isdir(copies) and os.rename(copies, copies + '.away')
    rig.start(); n = Next(b, 'h'); n.hash('#/'); time.sleep(2); n.hash('#/history'); note = lambda: n.text('[data-import]').replace('\n', ' ')
    seen = []; end = time.time() + 60; opened = False
    while time.time() < end:
        t = note()
        if not seen or seen[-1] != t: seen.append(t); print('      row:', t, flush=True); n.shot('%s-import-%d' % (provider, len(seen)))
        if not opened and time.time() > end - 58:
            m = Next(b, 'c'); m.hash('#/s/' + ids[7]); c('importing', 'a chat not saved yet opens whole', lambda: (m.shows('answer-7-kiwi', 20, '[data-tx]'), m.text())); opened = True
        if 'no transcript' in t or ('saved' in t and 'to go' not in t and 'still' not in t and time.time() > end - 25): break
        time.sleep(0.5)
    c('imported', 'the row says two had no transcript', lambda: (note().find('2 sessions had no transcript') >= 0, note()))
    print('      engine:', json.dumps(rig.bus('sessions.chatImport', {}))[:400], '| history row:', [{k: r.get(k) for k in ('firstPrompt', 'title', 'userPrompts', 'toolCalls')} for r in rig.bus('sessions.history', {})['sessions'] if r['sessionId'] == ids[3]])
    m.hash('#/s/' + ids[3]); time.sleep(3); m.shot(provider + '-import-gone-chat'); c('imported', 'a chat whose file is gone says so', lambda: (not m.shows('Loading', 0.1) and len(m.tx()) > 0, m.text())); print('     its page:', m.text()[:400].replace('\n', ' / '))
    for p in gone: os.rename(p + '.away', p)
    n.eval("document.querySelector('[data-import-again]')?.click()"); c('files back, retry', 'all are saved', lambda: (n.wait("const t = document.querySelector('[data-import]').innerText; return t.includes('12 sessions are saved') && !t.includes('no transcript')", 30), note())); n.shot(provider + '-import-after-retry')
    m.hash('#/'); time.sleep(.5); m.hash('#/s/' + ids[3]); c('files back, retry', 'the chat shows now', lambda: (m.shows('answer-3-kiwi', 20, '[data-tx]'), m.text()))
    k = Next(b, 'k'); c('files back, retry', 'search finds it on the page', lambda: (k.hash('#/history'), time.sleep(1), k.fill('input[type=search]', 'question-3-old'), k.wait('return !!document.querySelector("[data-hit]")', 15))[-1])
    lose_files(); rig.restart(); time.sleep(1); k.reload(); k.hash('#/history'); time.sleep(1); k.fill('input[type=search]', 'answer-5-kiwi')
    c('files gone', 'search finds an imported chat and opens it', lambda: (bool(k.wait('return !!document.querySelector("[data-hit]")', 15)) and (k.click('[data-hit]'), k.shows('question-5-old', 15, '[data-tx]'))[1], k.text()[:500])); print('      row at the end:', note())


if __name__ == '__main__':
    try:
        if what == 'sub': rig.fake = subprocess.Popen(['python3', HERE + '/agents_model.py', str(rig.model), rig.log])
        rig.start(); rig.bus('config.save', {'ui': {'simpleChat': False}}); {'import': importing}.get(what, globals().get(what))(Browser(rig)); out.save()
    finally: rig.close()
