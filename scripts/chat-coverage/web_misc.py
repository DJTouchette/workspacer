#!/usr/bin/env python3
"""Rarer things the web pages show of a chat.
  web_misc.py subagent <provider>    a subagent's chat, from its row on the phone
  web_misc.py react <provider>       reactions, yours and the assistant's
  web_misc.py unsaved                chats.db that cannot be opened
  web_misc.py terminal               a Claude in a terminal (its chat is read from its file)
  web_misc.py past <provider>        an old session no list has any more
  web_misc.py cut <provider>         the engine's own record of an answer it was killed in
  web_misc.py down <provider>        an answer that ends while the engine is down, on a page left open
  web_misc.py paused <provider>      never ended, only the app closed: how it reads
  web_misc.py again <provider> [quiet s] [killed s]   times the start and the next turn, over five kills (killed -1: none)
  web_misc.py hung <provider>        the engine's start while its agent does not answer (SIGSTOP)
  web_misc.py approve <provider>     a pending approval, answered on each page
  web_misc.py scroll <provider>      reading older messages over an engine restart
  web_misc.py sendended <provider>   a message to an ended session, as /m and /remote send it
  web_misc.py kinds <provider>       every kind of item of a chat, on each page"""
from web_lib import *

what, provider = sys.argv[1], (sys.argv + [''])[2]
rig = WebRig('web-%s%s' % (what, provider)); out = Results(what + ('-' + provider if provider else ''))
c = lambda phase, name, run: out.check(provider or '-', phase, name, run)
PROMPT = 'inner-question-lemon\nTOOL echo $((70+7))-date\nSAY inner-answer-pear'
SUB = {'claude': 'CALL Agent ' + json.dumps({'description': 'Look around', 'prompt': PROMPT, 'subagent_type': 'general-purpose', 'run_in_background': False}),
       'copilot': 'CALL task ' + json.dumps({'name': 'looker', 'agent_type': 'general-purpose', 'mode': 'sync', 'description': 'Look around', 'prompt': PROMPT}),
       'opencode': 'CALL task ' + json.dumps({'description': 'Look around', 'prompt': PROMPT, 'subagent_type': 'general'}),
       'codex': 'CALL spawn_agent ' + json.dumps({'message': PROMPT, 'agent_type': 'default'})}
SUB['acp'] = SUB['opencode']


def subagent(b):
    id = rig.launch(provider, 'question-1-mango\n%s\nSAY answer-1-kiwi' % SUB[provider])
    rig.has(id, 'answer-1-kiwi', 90); rig.settled(id); time.sleep(1)
    kids = rig.bus('sessions.snapshot', {'sessionId': id}).get('subagents') or []
    print('     subagents:', json.dumps(kids)[:500], '| calls', [(i['name'], str(i['input'])[:100]) for i in rig.items(id) if i['kind'] == 'tool_use'], flush=True)
    def look(phase):
        now = rig.bus('sessions.snapshot', {'sessionId': id}).get('subagents') or []
        c(phase, 'the row names the subagent', lambda: (bool(now), 'none'))
        n = Next(b, 's'); n.chat(id); n.shows('answer-1-kiwi', 20, '[data-tx]'); n.expand(); time.sleep(0.5)
        n.shot('%s-%s-next-parent-of-sub' % (provider, phase))
        c(phase, 'next: its card opens', lambda: (bool(n.eval('return document.querySelectorAll("[data-child-open]").length')), n.tx()[-400:]))
        for kid in now or kids:
            n.hash('#/s/%s/a/%s' % (id, kid['id'])); n.shows('inner-answer-pear', 8, '[data-tx]'); time.sleep(0.5)
            def chat():
                n.expand(); t = n.tx(); return ('77-date' in t and t.count('inner-answer-pear') > t.count('SAY inner-answer-pear'), t[:500])
            c(phase, 'next: the subagent\'s chat', chat); n.shot('%s-%s-next-subagent' % (provider, phase)); break
        n.close()
    look('running'); rig.restart(); rig.settled(id); look('killed+up'); rig.end(id); time.sleep(1); look('stopped'); rig.restart(); look('stopped+up')


def react(b):
    said = rig.bus('lookout.open', {'provider': provider}); id = said.get('sessionId'); rig.settled(id, 60)
    rig.say(id, ask(1, tool=False)); rig.has(id, 'answer-1-kiwi', 90); rig.settled(id)
    n = Next(b, 'r'); n.chat(id); n.shows('answer-1-kiwi', 20, '[data-tx]'); time.sleep(1)
    def leave():
        n.eval("[...document.querySelectorAll('[data-react-pick]')].pop().click()"); time.sleep(0.4)
        n.eval("document.querySelector('[data-react][aria-label*=Heart]').click()"); time.sleep(1.5); return holds(n.tx(), '❤️')
    c('running', 'next: my reaction shows', leave)
    n.send('question-2-mango\nCALL react {}\nSAY answer-2-kiwi'); rig.has(id, 'answer-2-kiwi', 60); rig.settled(id); time.sleep(2)
    c('running', "next: the assistant's reaction shows", lambda: (bool(n.eval("return document.querySelectorAll('.reacted').length")), n.tx()[-400:]))
    n.shot(provider + '-running-next-react')
    def look(phase):
        m = Next(b, 'r2'); m.chat(id); m.shows('answer-2-kiwi', 20, '[data-tx]'); time.sleep(1)
        c(phase, 'next: both reactions show', lambda: ('❤️' in m.tx() and bool(m.eval("return document.querySelectorAll('.reacted').length")), json.dumps(rig.http('GET', '/sessions/%s/conversation' % id)[1].get('reactions')) + m.tx()[-400:]))
        m.shot('%s-%s-next-react' % (provider, phase)); m.close()
    rig.restart(); rig.settled(id); time.sleep(2); look('killed+up'); n.close()
    try: rig.end(id)
    except Exception as e: print('     end:', e)
    time.sleep(1); look('stopped'); rig.restart(); look('stopped+up')


def unsaved(b):
    """The rig was started once with a good file; it is swapped for a bad one."""
    global provider
    provider = 'antigravity'
    good = rig.launch(provider, ask(1)); rig.has(good, 'answer-1-kiwi'); rig.settled(good); rig.end(good); rig.stop(); db = rig.root + '/data/chats.db'
    for f in ('-wal', '-shm'):
        if os.path.exists(db + f): os.remove(db + f)
    shutil.copy(db, rig.root + '/good.db'); open(db, 'wb').write(b'not a database at all, not at all. ' * 400); rig.start()
    print('     health:', rig.bus('sessionOpen.get', {}).get('chatsProblem'), flush=True)
    new = rig.launch(provider, ask(2)); rig.has(new, 'answer-2-kiwi'); rig.settled(new)
    n = Next(b, 'u'); n.shows('saved chats', 10); n.shot('unsaved-next-list')
    c('running', 'next: says that chats are not saved', lambda: holds(n.text(), 'problem with your saved chats'))
    n.chat(new); c('running', 'next: a new chat still shows', lambda: holds(n.tx(), 'answer-2-kiwi'))
    n.hash('#/s/' + good); time.sleep(2.5); n.shot('unsaved-next-old-chat'); t = n.text()
    c('stopped', 'next: an old chat says it cannot be read', lambda: (re.search(r"could not|cannot|can.t|problem|unreadable|error", t, re.I) is not None, t))
    n.hash('#/'); time.sleep(0.5); n.eval("document.querySelector('[data-chats-read]').click()"); time.sleep(0.5)
    c('running', 'next: read once, it goes', lambda: 'problem with your saved chats' not in n.text())
    o = Old(b, 'uo'); time.sleep(1); o.shot('unsaved-old-list'); c('running', 'm: says that chats are not saved', lambda: (re.search('saved chats|not (being )?saved|cannot save', o.text(), re.I) is not None, o.text()[:300]))
    o.chat(good); time.sleep(2); o.shot('unsaved-old-chat'); c('stopped', 'm: an old chat says it cannot be read', lambda: (re.search(r"could not|cannot|problem|error", o.text(), re.I) is not None, o.text()))
    r = Remote(b, 'ur'); time.sleep(1); c('running', 'remote: says that chats are not saved', lambda: (re.search('saved chats|not (being )?saved|cannot save', r.text(), re.I) is not None, r.text()[:300]))
    for i in range(len(rig.bus('sessions.snapshots', {}))):
        r.eval("document.querySelectorAll('.card .cwd')[arg].click()", i); time.sleep(1.5); print('     remote chat %d: %r' % (i, r.text('#msgs')[:200])); r.shot('unsaved-remote-%d' % i); r.eval("document.querySelector('.back, #back, #backBtn').click()"); time.sleep(0.3)
    rig.stop(); shutil.copy(rig.root + '/good.db', db); rig.start()
    m = Next(b, 'u2'); m.chat(good); c('good file back', 'next: the old chat is whole', lambda: (m.shows('answer-1-kiwi', 15, '[data-tx]'), m.text())); m.hash('#/'); time.sleep(1)
    c('good file back', 'next: no notice', lambda: 'problem with your saved chats' not in m.text())


def terminal(b):
    global provider
    provider = 'claude'
    id = rig.launch('claude', ask(1), transport='pty')
    c('running', 'agent answers', lambda: (rig.has(id, 'answer-1-kiwi', 90), str(rig.row(id))[:500])); rig.settled(id)
    print('     transport', rig.row(id).get('transport'))
    n = Next(b, 't'); n.chat(id); n.send(ask(2)); rig.has(id, 'answer-2-kiwi'); rig.settled(id); time.sleep(2)
    o = Old(b, 'to'); o.chat(id); o.shows('answer-2-kiwi')
    def look(phase, turns):
        n.expand(); c(phase, 'next left open: whole, once', lambda: whole(n.tx(), turns)); c(phase, 'next: tool output', lambda: holds(n.tx(), '41-lime')); c(phase, 'm left open: whole, once', lambda: whole(o.text(), turns)); n.shot('terminal-%s-next' % phase)
        r = Remote(b, 'tr'); r.wait('return !!document.querySelector(".card")'); r.click('.card .cwd'); r.shows('answer-%d-kiwi' % turns); c(phase, 'remote: whole, once', lambda: whole(r.text('#msgs'), turns)); r.close()
    look('running', 2); rig.restart(); rig.settled(id); time.sleep(17); look('killed+up', 2)
    if rig.row(id).get('mode') != 'stopped': n.send(ask(3)); rig.has(id, 'answer-3-kiwi'); rig.settled(id); time.sleep(3); look('killed+up, goes on', 3)
    rig.end(id); time.sleep(2); look('stopped', 3 if rig.has(id, 'answer-3-kiwi', 1) else 2)


def past(b):
    """Hidden and stopped, a session is only in History."""
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id); rig.end(id); time.sleep(0.5)
    rig.bus('sessionArchive.set', {'sessionId': id, 'archived': True}); rig.restart(); time.sleep(1)
    n = Next(b, 'p'); time.sleep(1); c('stopped+up', 'next: not on the list', lambda: not n.eval('''return !!document.querySelector('[data-open="' + arg + '"]')''', id))
    n.hash('#/history'); time.sleep(1); n.shot(provider + '-past-next-history'); n.eval('''document.querySelector('[data-open="' + arg + '"]').click()''', id)
    c('stopped+up', 'next: opened from History', lambda: (n.shows('answer-1-kiwi', 15, '[data-tx]') and whole(n.tx(), 1), n.text()))
    n.shot(provider + '-past-next-chat')
    c('stopped+up', 'next: says how it goes on', lambda: (True, print('     dock:', n.text('[data-dock]').replace('\n', ' / '))))
    o = Old(b, 'po'); time.sleep(1.5); o.shot(provider + '-past-old-list'); t = o.text()
    listed = o.eval('''return [...document.querySelectorAll('[data-resume],[data-open],[data-f]')].map((e) => [e.dataset.resume || '', e.dataset.open || '', e.dataset.f || ''].join('|'))'''); print('     m offers:', listed)
    o.eval("const f = document.querySelector('[data-f=archived]'); if (f) f.click()"); time.sleep(0.5); o.shot(provider + '-past-old-archived')
    def old():
        k = o.eval('''const e = document.querySelector('[data-open="' + arg + '"]') || document.querySelector('[data-resume="' + arg + '"]'); if (!e) return ''; e.click(); return e.dataset.open ? 'open' : 'resume' ''', id)
        time.sleep(3); o.shot(provider + '-past-old-chat'); return holds(o.text(), 'question-1-mango') if k == 'open' else (o.shows('question-1-mango', 8), 'it was offered as %r; now: %s; mode %s' % (k, o.text()[:300], rig.row(id).get('mode')))
    c('stopped+up', 'm: can be read', old)
    print('     after /m tapped it, the session is', rig.row(id).get('mode'))


def kinds(b):
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id); n = Next(b, 'k'); n.chat(id)
    def turn(text, wait=40): rig.say(id, text); time.sleep(1.5); rig.settled(id, wait); time.sleep(0.5)
    turn('question-2-mango\nTOOL echo oops-fig >&2; exit 3\nSAY answer-2-kiwi')
    turn('question-3-mango\nSAY ## Heading-fig\nSAY * bullet-date')
    if provider == 'claude': turn('/compact'); turn('/cost')
    rig.bus('sessions.setModel', {'sessionId': id, 'model': {'claude': 'haiku', 'codex': 'gpt-5.1-codex-mini'}.get(provider, 'other-model')}) if provider in ('claude', 'codex') else None
    turn('question-4-mango\nCALL %s' % {'claude': 'TodoWrite {"todos":[{"content":"step-olive","status":"pending","activeForm":"x"}]}', 'codex': 'update_plan {"plan":[{"step":"step-olive","status":"pending"}]}'}.get(provider, 'todowrite {"todos":[{"content":"step-olive","status":"pending","priority":"low"}]}'))
    rig.say(id, 'question-5-mango\nSLOW 30\nSAY ' + ' '.join('zz%02d' % i for i in range(40))); time.sleep(5); rig.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'}); rig.settled(id, 20); time.sleep(2)
    def look(phase):
        items = rig.items(id); print('     kinds:', {k: sum(i['kind'] == k for i in items) for k in {i['kind'] for i in items}}, flush=True)
        n = Next(b, 'k1'); n.chat(id); n.shows('question-5-mango', 20, '[data-tx]'); time.sleep(1); n.expand(); time.sleep(0.4); n.shot('%s-%s-next-kinds' % (provider, phase))
        o = Old(b, 'k2'); o.chat(id); o.shows('question-5-mango', 20); time.sleep(0.5); o.eval("document.querySelectorAll('main button, .body button').forEach((b) => { if (/step/i.test(b.innerText)) b.click(); })"); o.shot('%s-%s-old-kinds' % (provider, phase))
        r = Remote(b, 'k3'); r.wait('return !!document.querySelector(".card")'); r.click('.card .cwd'); r.shows('question-5-mango', 20); time.sleep(0.5); r.shot('%s-%s-remote-kinds' % (provider, phase))
        p = plugin_page(b, name='k4', session=id); p.shows('question-5-mango', 15, '#chat'); p.eval("document.querySelectorAll('details').forEach((d) => d.open = true)"); p.shot('%s-%s-timeline-kinds' % (provider, phase))
        pages = {'next': n.tx(), 'm': o.text(), 'remote': r.text('#msgs'), 'timeline': p.eval("return document.querySelector('#chat').innerText")}
        for name, text in pages.items():
            flat = re.sub(r'[\s#*`]+', '', text)
            lost = []
            for i in items:
                said = i.get('text') or i.get('output') or (i['kind'] == 'slash_command' and i['name']) or (i['kind'] == 'plan' and i['steps'][0].get('step', '')) or (i['kind'] in ('compaction', 'model_switch', 'decision') and {'compaction': 'ompact', 'model_switch': str(i.get('model')), 'decision': 'llowed'}[i['kind']]) or (i['kind'] == 'tool_result' and i['content']) or ''
                said = re.sub(r'[\s#*`]+', '', str(said))[:24]
                if said and said not in flat: lost.append((i['kind'], said))
            c(phase, name + ': shows every item', lambda: (not lost, lost))
        for x in (n, o, r, p): x.close()
    n.close(); look('running'); rig.restart(); rig.settled(id); time.sleep(1); look('killed+up'); rig.end(id); time.sleep(1); look('stopped')


def cut(b):
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    word = ['cc%02d' % i for i in range(40)]
    rig.say(id, 'question-cc-mango\nSLOW 16\nSAY %s end-cc-fig' % ' '.join(word)); time.sleep(8)
    said = lambda: ' '.join(str(t) for k, t in rig.chat(id) if 'assistant' in k)
    def count(): t = said(); n = [t.count(w) for w in word]; return set(n) == {1}, 'missing %s, doubled %s' % ([i for i, x in enumerate(n) if not x], [i for i, x in enumerate(n) if x > 1])
    print('     before the kill:', count()[1]); rig.kill(); time.sleep(2); rig.start(); rig.has(id, 'end-cc-fig', 90); rig.settled(id)
    c('killed mid-answer', 'engine: whole answer once', count); time.sleep(20); c('20 s later', 'engine: whole answer once', count)
    rig.say(id, ask(2)); rig.has(id, 'answer-2-kiwi'); rig.settled(id); c('a turn later', 'engine: whole answer once', count)
    rig.restart(); rig.settled(id); time.sleep(2); c('killed again', 'engine: whole answer once', count)
    rig.end(id); time.sleep(1); c('stopped', 'engine: whole answer once', count); rig.restart(); c('stopped+up', 'engine: whole answer once', count)


def down(b):
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id); n = Next(b, 'n'); n.chat(id); o = Old(b, 'o'); o.chat(id); o.shows('answer-1-kiwi')
    def counters(): r = rig.http('GET', '/sessions/%s/conversation' % id)[1]; return {k: r.get(k) for k in ('seq', 'epoch', 'idle_epoch')}
    words = ['dd%02d' % i for i in range(40)]
    rig.say(id, 'question-dd-mango\nSLOW 8\nSAY %s end-dd-fig' % ' '.join(words)); time.sleep(4); print('     before', counters())
    rig.kill(); time.sleep(12); rig.start(); done = rig.has(id, 'end-dd-fig', 60); rig.settled(id); print('     after', counters(), 'whole', done)
    def seen(p): t = (p.tx if p is not o else p.text)().split('end-dd-fig', 1)[-1]; missing = [w for w in words if w not in t]; return not missing, 'missing %s' % missing
    time.sleep(20); c('answer while down', 'm left open: whole', lambda: seen(o)); c('answer while down', 'next left open: whole', lambda: seen(n)); n.shot(provider + '-down-next')
    n.hash('#/'); time.sleep(1); n.chat(id); time.sleep(3); c('answer while down', 'next, the chat closed and opened: whole', lambda: seen(n))
    f = Next(b, 'f'); f.chat(id); f.shows('end-dd-fig'); time.sleep(1); c('answer while down', 'next loaded anew: whole', lambda: seen(f))


def paused(b):
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id); rig.restart(hard=False); time.sleep(3)
    print('     mode', rig.row(id).get('mode'), 'set', json.dumps(rig.bus('sessionOpen.get', {}))[:300])
    n = Next(b, 'n'); n.wait('return !!document.querySelector("[data-open]")', 10); time.sleep(1); print('     next list:', n.eval('''return document.querySelector('[data-open="' + arg + '"]').innerText''', id).replace('\n', ' / '))
    n.chat(id); n.shows('answer-1-kiwi', 10, '[data-tx]'); time.sleep(1); print('     next dock:', n.text('[data-dock]').replace('\n', ' / ')); n.shot(provider + '-paused-next')
    o = Old(b, 'o'); time.sleep(1.5); print('     m list:', o.text()[-200:].replace('\n', ' / ')); o.chat(id); time.sleep(1); print('     m box:', o.eval("return document.querySelector('#msg').placeholder"), o.eval("return document.querySelector('#send').disabled")); o.shot(provider + '-paused-old')
    c('app closed', 'm: whole', lambda: whole(o.text(), 1)); c('app closed', 'next: whole', lambda: whole(n.tx(), 1))
    r = Remote(b, 'r'); r.wait('return !!document.querySelector(".card")', 10); print('     remote:', r.text()[:160].replace('\n', ' / '))
    n.send(ask(2)); c('app closed', 'next: a message goes on from here', lambda: (rig.has(id, 'answer-2-kiwi', 60) and whole(n.tx(), 2), n.tx()))


def again(b):
    quiet, dead = (float(sys.argv[3]) if len(sys.argv) > 3 else 25, float(sys.argv[4]) if len(sys.argv) > 4 else 1)
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    for n in range(2, 7):
        time.sleep(quiet); t = time.time(); starts = 1 if dead < 0 else 0   # -1: a control, nothing is killed
        if dead >= 0: rig.kill(); time.sleep(dead); t = time.time()
        while dead >= 0:
            starts += 1
            try: rig.start(); break
            except RuntimeError as e:
                print('     start %d failed after %.1f s: %s' % (starts, time.time() - t, str(e).strip()[-60:]), flush=True)
                if starts == 4: raise
        up = time.time() - t; rig.settled(id); t = time.time(); rig.say(id, ask(n)); done = rig.has(id, 'answer-%d-kiwi' % n, 150); took = time.time() - t
        c('kill %d' % (n - 1), 'up at the first start, within 15 s', lambda: (starts == 1 and up < 15, '%d starts, %.1f s' % (starts, up)))
        c('kill %d' % (n - 1), 'the next turn is answered within 20 s', lambda: (done and took < 20, 'answered %s after %.1f s; %s' % (done, took, rig.chat(id)[-2:])))
        print('     up %.1f s, turn %.1f s' % (up, took), flush=True)


def hung(b):
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id); rig.kill(); want = ('HOME=' + rig.home).encode(); held = []
    for pid in filter(str.isdigit, os.listdir('/proc')):
        try:
            exe, line = os.readlink('/proc/%s/exe' % pid), open('/proc/%s/cmdline' % pid).read().replace('\0', ' ')
            if want in open('/proc/%s/environ' % pid, 'rb').read().split(b'\0') and 'wks-shim' not in exe + line and int(pid) != rig.fake.pid: os.kill(int(pid), signal.SIGSTOP); held.append((int(pid), line[:80]))
        except (OSError, PermissionError): pass
    print('     held:', held, flush=True); t = time.time()
    def up(): rig.start(); return time.time() - t < 15, '%.1f s' % (time.time() - t)
    ok = c('agent hangs', 'the engine starts within 15 s', up); print('     up %s after %.1f s' % (ok, time.time() - t))
    for pid, _ in held:
        try: os.kill(pid, signal.SIGCONT)
        except OSError: pass
    if ok: rig.say(id, ask(2)); c('agent goes on', 'the next turn is answered', lambda: (rig.has(id, 'answer-2-kiwi'), rig.chat(id)[-2:]))
    else: rig.start(); c('agent goes on', 'second start: the session still runs', lambda: (rig.row(id).get('mode') != 'stopped', rig.row(id).get('mode')))


def approve(b):
    line = lambda cmd: 'CALL exec_command ' + json.dumps({'cmd': cmd, 'sandbox_permissions': 'require_escalated', 'justification': 'to test'}) if provider == 'codex' else 'TOOL ' + cmd
    ask1 = lambda n, *files: 'question-%d-mango\n%s\nSAY answer-%d-kiwi' % (n, '\n'.join(line('touch %s && echo $((70+%d))-date' % (f, n)) for f in files), n)
    more = {'yolo': False} if provider in ('opencode', 'pi') else {'skipPermissions': False}
    id = rig.launch(provider, 'question-0-mango SAY', **more); rig.settled(id); time.sleep(1)
    made = lambda f: os.path.exists(rig.project + '/' + f)
    waits = lambda: rig.bus('sessions.snapshot', {'sessionId': id})
    def pending(wait=30, other=None):
        end = time.time() + wait
        while time.time() < end:
            s = waits()
            if s.get('pendingApproval') and s.get('pendingRequestId') != other: return s.get('pendingRequestId') or True
            time.sleep(0.2)
    n, o, r = Next(b, 'n'), Old(b, 'o'), Remote(b, 'r'); n.chat(id); o.chat(id); r.wait('return !!document.querySelector(".card")'); r.click('.card .cwd'); time.sleep(1)
    press = {'next': (n, '[data-approve="%s"]'), 'm': (o, 'main [data-approve][data-d="%s"], [data-approve][data-d="%s"]'), 'remote': (r, '#ask .%s')}
    i = 0
    for name, (p, button) in press.items():
        for d in ('yes', 'no'):
            i += 1; f = '%s-%s.txt' % (name, d); rig.say(id, ask1(i, f)); card = pending(); sel = button.replace('%s', d)
            def run():
                if not card: return False, 'the agent never asked: %s' % rig.chat(id)[-2:]
                if not p.wait('return !!document.querySelector(arg)', 10, sel): return False, 'no button: ' + p.text()[-300:]
                time.sleep(1.5); p.shot('%s-approve-%s-%s' % (provider, name, d)); p.click(sel)   # a card that has just come takes no tap
                end = time.time() + 30
                while time.time() < end and (waits().get('pendingApproval') or not (rig.has(id, 'answer-%d-kiwi' % i, 0) if d == 'yes' else rig.settled(id, 3))): time.sleep(0.3)
                time.sleep(1)
                return (made(f) == (d == 'yes') and not waits().get('pendingApproval'), 'file %s; still asks %s; %s' % (made(f), bool(waits().get('pendingApproval')), rig.chat(id)[-2:]))
            c('running', '%s: %s' % (name, 'Allow runs it' if d == 'yes' else 'Deny does not'), run)
            if waits().get('pendingApproval'): rig.bus('sessions.approve', {'sessionId': id, 'decision': 'no'}); rig.settled(id, 20)
    # Two in one turn: an answer to the first card does not land on the second.
    rig.say(id, ask1(9, 'first.txt', 'second.txt')); one = pending()
    if one:
        rig.bus('sessions.approve', {'sessionId': id, 'decision': 'yes', 'requestId': one}); two = pending(30, one)
        try: said = rig.bus('sessions.approve', {'sessionId': id, 'decision': 'yes', 'requestId': one})
        except Exception as e: said = str(e)
        time.sleep(1); c('running', 'an answer to the card before is not taken for this one', lambda: (bool(two) and two != one and not made('second.txt') and bool(waits().get('pendingApproval')), 'first %s, second %s, said %s, second.txt %s' % (one, two, str(said)[:120], made('second.txt'))))
        rig.restart(); time.sleep(3)
        c('killed+up', 'the pending approval is still on /m and /remote', lambda: (bool(pending(10)) and o.wait('return !!document.querySelector(\'[data-approve][data-d="yes"]\')', 15) and r.wait('return !!document.querySelector("#ask .yes")', 15), (str(waits().get('pendingApproval')), o.text()[-200:], r.text()[-200:])))
        o.eval('document.querySelector(\'[data-approve][data-d="yes"]\')?.click()'); c('killed+up', 'm: Allow runs it', lambda: (rig.has(id, 'answer-9-kiwi', 20) and made('second.txt'), rig.chat(id)[-2:]))


def scroll(b):
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    for i in range(2, 9): rig.say(id, ask(i)); rig.has(id, 'answer-%d-kiwi' % i); rig.settled(id)
    n = Next(b, 's'); n.chat(id); n.shows('answer-8-kiwi', 20, '[data-tx]'); time.sleep(1); o = Old(b, 'so'); o.chat(id); o.shows('answer-8-kiwi'); time.sleep(1)
    n.eval("const s = document.querySelector('[data-scroll]'); s.dispatchEvent(new Event('wheel')); s.scrollTop = 300; s.dispatchEvent(new Event('scroll'));")
    first = '''const s = document.querySelector('[data-scroll]'), top = s.getBoundingClientRect().top; const e = [...s.querySelectorAll('[data-tx] *')].find((x) => !x.children.length && x.innerText && x.getBoundingClientRect().top > top + 40); return [Math.round(s.scrollTop), e && e.innerText.slice(0, 40)]'''
    time.sleep(1); at = n.eval(first)
    for turn in ('killed+up', 'killed+up again'):
        rig.restart(); rig.settled(id); time.sleep(6)
        c(turn, 'next: stays at what is being read', lambda: (n.eval(first)[1] == at[1], '%s, then %s' % (at, n.eval(first))))
    rig.say(id, ask(9)); rig.has(id, 'answer-9-kiwi'); time.sleep(2)
    c('a new turn', 'next: stays at what is being read', lambda: (n.eval(first)[1] == at[1], '%s, then %s' % (at, n.eval(first))))


def sendended(b):
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    for i, wait in enumerate((0.2, 1, 5, 20)):
        rig.end(id); time.sleep(wait); word = 'question-%d-late' % i
        try: got = 'answered %r' % rig.bus('sessions.sendMessage', {'sessionId': id, 'text': word + '\nSAY hm'})
        except Exception as e: got = 'refused: ' + str(e)[:200]
        came = rig.has(id, word, 15, None)
        c('%s s after the end' % wait, 'a message is taken or refused, never lost', lambda: (came or got.startswith('refused'), 'came %s; %s; mode %s' % (came, got, rig.row(id).get('mode'))))
        print('     ', wait, got[:160], 'came', came, flush=True)
        rig.launch(provider, 'question-%d-back\nSAY ok' % i, resume=id); rig.has(id, 'question-%d-back' % i, 40, None); rig.settled(id)


if __name__ == '__main__':
    try:
        if what == 'kinds': with_plugin(rig)
        if what == 'approve':
            f = rig.home + '/.config/opencode/opencode.json'; said = dict(json.load(open(f)), permission={'bash': 'ask'}); open(f, 'w').write(json.dumps(said))
        rig.start(); rig.bus('config.save', {'ui': {'simpleChat': False}}); globals()[what](Browser(rig)); out.save()
    finally: rig.close()
