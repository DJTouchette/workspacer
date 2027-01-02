#!/usr/bin/env python3
"""Chats an older build (f2, c27) saved with Claude's <pasted_content> lines around a long message, opened by e4.
  marks.py make <older>            the stored state
  marks.py look|act|back <older>   with H_NEXT: look: starts, import, import-chats, search, History, without chats.db
      act: each session goes on, a rewind to before the long ones, forks, a delete | back: e4, then f2, then e4
  marks.py judge <older> <mode> <build> <control>   the same chats but for the marks?"""
from rule import *
import urllib.parse
STATE = STORE + '/../marks'; os.makedirs(STATE, exist_ok=True)
sys.path.insert(0, '/home/user/rev/clara'); import rewinds_lib as L
LINES = ['line %d of it' % i for i in range(9)]; OPEN, CLOSE = '<pasted_content id="zz9">', '</pasted_content id="zz9">'
class MRig(RRig):
    def start(self, *a, **k):
        if not self.fake or self.fake.poll() is not None: self.fake = subprocess.Popen(['python3', os.path.dirname(os.path.abspath(__file__)) + '/marks_model.py', str(self.model), self.log])
        return CRig.start(self, *a, **k)
import rule; rule.RRig = MRig
import base64
def raw(rig, id, b): return rig.http('POST', '/sessions/%s/input' % id, {'bytes_b64': base64.b64encode(b).decode(), 'newline': False})
def answered(rig, w, secs=30): return bool(until(lambda: any('said-' + w in str(r['answer'].get('text')) for r in rig.requests()), secs))
def put(s, w, text): s.sent['ask-' + w] = text; s.chat += ['ask-' + w, 'said-' + w]
def say(s, long=True, lines=None, text=None):
    """Sent from the app."""
    rig = s.rig; rig.settled(s.id, 20); w, t = s.prompt(lines if lines is not None else ['fence-' + s.name + str(s.n + 1)] + LINES if long else []); t = text(w) if text else t; put(s, w, t)
    try: rig.say(s.id, t)
    except Exception as e: print('  not taken, so pasted:', str(e)[:90]); paste(s, ('p', t))       # c27 holds a terminal for stopped after a /branch
    ok = answered(rig, w); time.sleep(1.5); rig.settled(s.id, 20); say_(ok, '%s %s answered' % (s.name, w)); return w
def begin(f, name, how, long=True):
    rig = f.rig; s = S(rig, name, how); s.sent = {}; w, t = s.prompt(['fence-' + name + '1'] + LINES if long else []); put(s, w, t); s.id = rig.launch('claude', t, transport=how); say_(answered(rig, w), name + ' begun'); time.sleep(2); f.add(s, name); return s
def typed_lines(s, w, lines):
    """Typed by a person, key after key as far as the terminal can tell: backslash and Enter between lines."""
    for l in lines[:-1]: raw(s.rig, s.id, l.encode()); time.sleep(.15); raw(s.rig, s.id, b'\\\r'); time.sleep(.15)
    raw(s.rig, s.id, lines[-1].encode()); time.sleep(.3); raw(s.rig, s.id, b'\r'); ok = answered(s.rig, w); time.sleep(1.5); say_(ok, '%s %s typed, answered' % (s.name, w))
def paste(s, *parts):
    for p in parts: raw(s.rig, s.id, b'\x1b[200~' + p[1].encode() + b'\x1b[201~' if p[0] == 'p' else p[1].encode()); time.sleep(.5)
    raw(s.rig, s.id, b'\r')
def build_state(f):
    rig = f.rig
    for how, n in (('pty', 'ta'), ('stream', 'ha')):           # first, middle, last
        s = begin(f, n, how); say(s, False); say(s); say(s, False); say(s)
    b = begin(f, 'tb', 'pty', False)
    w, t = b.prompt(['fence-tb2'] + LINES); put(b, w, 'see this: ' + t + ' what?'); paste(b, ('k', 'see this: '), ('p', t), ('k', ' what?')); say_(answered(rig, w), 'pasted beside typed words'); time.sleep(2)
    w, t = b.prompt(['fence-tb3'] + LINES); put(b, w, t); paste(b, ('p', '\n'.join(['first block'] + LINES + ['end of it'])), ('p', t)); say_(answered(rig, w), 'two blocks'); time.sleep(2)
    w, t = b.prompt(); x = [OPEN, 'ask-' + w, 'SAY said-' + w, CLOSE]; put(b, w, '\n'.join(x)); typed_lines(b, w, x)
    w, t = b.prompt(); x = ['ask-' + w, 'what is', OPEN, 'mine', CLOSE, 'SAY said-' + w]; put(b, w, '\n'.join(x)); typed_lines(b, w, x); say(b, False)
    h = begin(f, 'hb', 'stream', False); say(h, text=lambda w: '\n'.join([OPEN, 'ask-' + w, 'SAY said-' + w, CLOSE])); say(h, text=lambda w: '\n'.join(['ask-' + w, OPEN, 'mine', CLOSE, 'SAY said-' + w]))
    for how, n in (('pty', 'tq'), ('stream', 'hq')):           # three sent into a turn
        q = begin(f, n, how, False); w, t = q.prompt(['WAIT 6']); put(q, w, t); rig.say(q.id, t); time.sleep(1.5); q.chat.pop(); more = []
        for long in (True, False, True): w2, t2 = q.prompt(['fence-%s%d' % (n, q.n + 1)] + LINES if long else []); more.append((w2, t2)); rig.say(q.id, t2); time.sleep(.3)
        answered(rig, more[-1][0], 40); time.sleep(3); rig.settled(q.id); q.chat.append('said-' + w)
        for w2, t2 in more: q.sent['ask-' + w2] = t2; q.chat.append('ask-' + w2)
        q.chat += ['said-' + more[-1][0]]; say(q, False)
    a = begin(f, 'hg', 'stream', False); inner = '\n'.join([OPEN] + LINES + ['SAY child-words', CLOSE])
    w, _ = a.prompt(); t = '\n'.join(['ask-' + w, 'CALL Agent ' + json.dumps({'description': 'look', 'prompt': inner, 'subagent_type': 'general-purpose', 'run_in_background': False}), 'SAY said-' + w]); put(a, w, t); rig.say(a.id, t); say_(answered(rig, w, 40), 'subagent'); rig.settled(a.id, 20); time.sleep(2)
    w, _ = a.prompt(); t = '\n'.join(['ask-' + w, 'CALL Bash ' + json.dumps({'command': "printf '%s\\nresult words\\n%s\\n' '" + OPEN + "' '" + CLOSE + "'", 'description': 'x'}), 'SAY said-' + w]); put(a, w, t); rig.say(a.id, t); say_(answered(rig, w, 40), 'tool result'); time.sleep(2)
    c = begin(f, 'tc', 'pty'); c.rig.say(c.id, '/clear'); time.sleep(4); say(c); rig.say(c.id, '/branch'); time.sleep(4); say(c)
    for src, n in ((f.ss[0], 'fa'), (f.ss[1], 'fh')):
        k = S(rig, n, 'stream'); k.sent = dict(src.sent); k.chat = list(src.chat); k.id = rig.bus('launch.fork', {'sessionId': src.id})['sessionId']; rig.settled(k.id); f.add(k, n); say(k)
def item_list(rig, id):
    """What the chat shows: kind, text, for a message its id."""
    return [(i['kind'], str(i.get('text') or i.get('content') or i.get('name') or ''), i.get('uuid') or '') for i in rig.items(id)]
def subs(f):
    for s in f.ss:
        if s.label == 'hg':
            for p in glob.glob(f.rig.home + '/.claude/projects/*/%s/subagents/agent-*.jsonl' % s.id):
                i = os.path.basename(p)[6:-6]; st, r = f.rig.http('GET', '/sessions/%s/subagents/%s/conversation' % (s.id, i)); print('  the subagent\'s chat', st, [(x.get('kind'), str(x.get('text'))[:60], '...', str(x.get('text'))[-50:]) for x in (r.get('items', []) if isinstance(r, dict) else [])]); print('  its first row', open(p).readline()[:400])
def bare(t): return re.sub(r'\n?</?pasted_content id="[0-9a-f]{4}">\n?', '', t)
def view(f, when):
    rig = f.rig; out = {}
    for s in f.ss:
        it = item_list(rig, s.id); out[s.label] = it; ws = [w for k, t, _ in it for w in words(k, t)]; tags = [t[:45] for k, t, _ in it if re.search(r'pasted_content id="[0-9a-f]{4}"', t)]
        twice = sorted({w for w in ws if ws.count(w) > 1}); gone = [w for w in s.chat if w not in ws]; order = [w for w in ws if w in s.chat] == [w for w in s.chat if w in ws]
        cut = []
        for k, t, _ in it:
            for w in (words(k, t) if 'user' in k else []):
                want = s.sent.get(w)
                if want and len(words(k, t)) == 1 and re.sub(r'\s+', '', bare(t)) != re.sub(r'\s+', '', want): cut.append((w, t[:60], '...', t[-40:]))
        if twice or gone or not order or tags or cut: print('  %s %s: %s' % (when, s.label, dict(twice=twice, gone=gone, order=order, tags=tags, other_text=cut)), flush=True)
    f.out.setdefault('views', {})[when] = out; return out
def search(rig, q):
    s, r = rig.http('GET', '/search?q=' + urllib.parse.quote(q)); return [(h['session_id'], h['kind'], h['snippet'], h.get('item')) for h in r.get('results', [])] if s == 200 and isinstance(r, dict) else (s, str(r)[:100]), (r.get('incomplete') if isinstance(r, dict) else None)
def finds(f, when):
    rig = f.rig
    for q in ['fence-%s1' % s.label for s in f.ss if s.label in ('ta', 'ha', 'tc')] + ['fence-ta3', 'fence-tq3', 'fence-hq5', 'fence-tb3', 'line 4 of it', 'pasted_content']:
        t = time.time(); hits, inc = search(rig, q); f.out.setdefault('search', {})[when + ' ' + q] = [(f.N.get(h[0], h[0][:6]), h[1], h[2]) for h in hits] if isinstance(hits, list) else hits
        print('  %s search %-15r %.2fs %d hits %s tags %d, same item twice %s %s' % (when, q, time.time() - t, len(hits), [f.N.get(h[0], '?') for h in hits][:12], sum('pasted_content id="' in str(h) for h in hits), len(hits) != len({(h[0], h[3]) for h in hits if len(h) > 3}), inc or ''), flush=True)
    s, h = rig.http('GET', '/history'); f.out.setdefault('titles', {})[when] = {f.N.get(r.get('session_id'), '?'): str(r.get('first_prompt'))[:80] for r in h['sessions']}; print('  %s titles' % when, f.out['titles'][when])
def up(f): f.rig.restart(hard=False); time.sleep(1)
def on(f, s, long=True):
    s.transport = s.transport
    try: w, t = s.prompt(['fence-' + s.name + str(s.n + 1)] + LINES if long else []); f.rig.launch('claude', t, resume=s.id, transport=s.transport); put(s, w, t); say_(answered(f.rig, w), '%s resumed, answered' % s.label); time.sleep(2); f.rig.settled(s.id, 10)
    except Refused as e: print('  refused', s.label, str(e)[:200])
def load(older): 
    f = restore('marks', older, STATE + '/%s.tgz' % older)
    sent = json.load(open(STATE + '/%s.sent.json' % older))
    for s in f.ss: s.sent = sent[s.label]
    return f
if __name__ == '__main__':
    mode, older = sys.argv[1:3]
    if mode.startswith('way'):
        # Messages on their way at the moment of the update: <wait-stop|way-kill> <older>, a pause after the last send in H_PAUSE
        b = NEXT; f = F('marks-%s-%s-%s' % (mode, b, os.environ.get('H_RUN', '')), older); rig = f.rig; rig_env = rig.env; rig.env = lambda: dict(rig_env(), WORKSPACER_AGENT_SHIM='detach')
        try:
            use(older); rig.start(); ss = [begin(f, 'tb', 'pty', False), begin(f, 'hb', 'stream', False), begin(f, 'ti', 'pty', False), begin(f, 'hi', 'stream', False), begin(f, 'tl', 'pty', False)]; told = {}
            def send(s, long, *more):
                w, x = s.prompt((['fence-%s%d' % (s.name, s.n + 1)] + LINES if long else []) + list(more)); s.sent['ask-' + w] = x; told.setdefault(s.label, []).append(w)
                try: rig.say(s.id, x)
                except Exception as e: print('  refused', w, str(e)[:120]); told[s.label].pop()
            for s in ss[:2]: send(s, False, 'WAIT 8')
            time.sleep(2)
            for s in ss[:2]: send(s, True); send(s, False)
            send(ss[3], True); send(ss[2], False); send(ss[4], True); time.sleep(float(os.environ.get('H_PAUSE', 0)))
            rig.stop() if mode == 'way-stop' else rig.kill(); time.sleep(float(os.environ.get('H_GAP', 1))); use(b); rig.start(); print('  started'); time.sleep(25)
            def count(when):
                main = [r for r in rig.requests() if r['tools'] and not r['answer'].get('compaction')]; import collections
                for s in ss:
                    it = item_list(rig, s.id); shown = [(w, sum('ask-' + w in t for k, t, _ in it if 'user' in k)) for w in told[s.label]]; mine = [r for r in main if any('ask-%s-01x' % s.name in t for c, t in r['turns'])]; last = mine[-1]['turns'] if mine else []
                    model = [(w, sum(t.count('ask-' + w) for c, t in last if c == 'user')) for w in told[s.label]]; notes = [t[:90] for k, t, _ in it if 'got' in t or 'did not' in t or 'stopped before' in t]
                    f.out.setdefault('way', {}).setdefault(when, {})[s.label] = [shown, model, notes]; good = all(n == 1 for _, n in shown); once = all(n <= 1 for _, n in model); unsaid = [w for (w, n) in model if n == 0]
                    print('  %-4s %s %s: shown %s, at the model %s%s' % ('ok' if good and once and (not unsaid or notes) else 'BAD', when, s.label, shown, model, ', notes %s' % notes if notes else ''), rig.row(s.id).get('mode'), flush=True)
            count('after'); up(f); time.sleep(3); count('a start')
            for s in ss:
                if rig.row(s.id).get('mode') != 'stopped': w, x = s.prompt(); told[s.label].append(w); rig.say(s.id, x); print('  next', w, answered(rig, w, 20))
            time.sleep(2); count('a message on'); [f.kill(s) for s in ss]; up(f); import_all(rig); time.sleep(1); count('ended'); print('  unsent left', sql(rig, 'select session_id, text, step from unsent') if b != 'f2' and sql(rig, "select name from sqlite_master where name='unsent'") else '-'); panics(rig)
        finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
        sys.exit()
    if mode in ('live', 'own'):
        b = NEXT; f = F('marks-%s-%s' % (mode, b), older); rig = f.rig; rig_env = rig.env; rig.env = lambda: dict(rig_env(), WORKSPACER_AGENT_SHIM='detach')
        try:
            if mode == 'live':                  # open through the update, a long message before and after, and one asked in between
                use(older); rig.start(); t, h, q = begin(f, 'ta', 'pty'), begin(f, 'ha', 'stream'), begin(f, 'tq', 'pty', False)
                for s in (t, h): say(s, False); say(s)
                w, x = q.prompt(['fence-tq2'] + LINES + ['WAIT 7']); put(q, w, x); rig.say(q.id, x); time.sleep(1.5); view(f, 'before'); rig.stop(); use(b); rig.start(); time.sleep(3); view(f, 'updated'); say_(answered(rig, w), 'the turn that went through the update'); time.sleep(3)
                for s in (t, h, q): say(s); say(s, False)
                view(f, 'after'); up(f); view(f, 'a start, still open'); say(t); rig.restart(); time.sleep(2); view(f, 'kill -9'); [f.kill(s) for s in f.ss]; up(f); import_all(rig); view(f, 'ended'); finds(f, 'ended')
            else:                               # the app sends what has Claude's own marks in it
                use(b); rig.start(); t, h = begin(f, 'ta', 'pty', False), begin(f, 'ha', 'stream', False)
                forms = [lambda w: '\n'.join([OPEN, 'ask-' + w, 'SAY said-' + w, CLOSE]), lambda w: '\n'.join(['ask-' + w, OPEN, 'mine', CLOSE, 'SAY said-' + w]), lambda w: '\n'.join([OPEN, 'ask-' + w] + LINES + ['SAY said-' + w, CLOSE]), lambda w: '\n'.join(['ask-' + w, OPEN] + LINES + [CLOSE, 'SAY said-' + w])]
                for s in (t, h):
                    for x in forms: say(s, text=x)
                view(f, 'sent'); up(f); time.sleep(6); view(f, 'a start')
                for s in (t, h):
                    for x in forms: 
                        say(s, text=x)
                        if 'end' in sys.argv: f.end(s); time.sleep(4); view(f, 'ended'); rig.launch('claude', None, resume=s.id, transport=s.transport); time.sleep(6)
                        else: rig.restart(); time.sleep(8); view(f, 'kill -9 behind it')
                print('  asked of the model', {m: n for m in [w for s in (t, h) for w in s.chat if w[0] == 'a'] for n in [max(sum(q.count(m) for r, q in z['turns'] if r == 'user') for z in rig.requests())] if n != 1}, 'the chat of ta:', [(k, x[:200]) for k, x, _ in item_list(rig, t.id)]); print('  of ha:', [(k, x[:120]) for k, x, _ in item_list(rig, h.id)])
            [f.kill(s) for s in f.ss]; rig.stop(); rig.drop_chats(); rig.start(); import_all(rig); time.sleep(2); view(f, 'empty chats.db'); f.out['N'] = f.N; f.out['chat'] = {s.label: s.chat for s in f.ss}; panics(rig); json.dump(f.out, open('%s/%s-%s.%s.json' % (STATE, mode, older, b), 'w'))
        finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
    elif mode == 'make':
        f = F('marks', older); rig = f.rig
        try:
            use(older); rig.start(); build_state(f); view(f, 'older'); print({k: re.findall(r'pasted_content id="[0-9a-f]{4}"', open(p).read()).__len__() for p in glob.glob(rig.home + '/.claude/projects/*/*.jsonl') for k in [f.N.get(os.path.basename(p)[:-6], os.path.basename(p)[:6])]}); [f.kill(x) for x in f.ss]; time.sleep(2); rig.stop(); json.dump({s.label: s.sent for s in f.ss}, open(STATE + '/%s.sent.json' % older, 'w')); snapshot(f, STATE + '/%s.tgz' % older)
        finally: rig.close()
    else:
        f = load(older); rig = f.rig; L.rig = rig; b = NEXT
        try:
            use(b); rig.start()
            if mode == 'look':
                finds(f, 'at once'); view(f, 'first'); up(f); view(f, 'second start'); import_all(rig); time.sleep(1); view(f, 'import'); c = rig.cli('import-chats'); print('  import-chats:', (c.stdout + c.stderr).strip()[-100:]); view(f, 'import-chats'); finds(f, 'later')
                subs(f); rig.stop(); rig.drop_chats(); rig.start(); import_all(rig); time.sleep(2); view(f, 'empty chats.db'); finds(f, 'empty chats.db'); subs(f)
            if mode == 'act':
                by = {s.label: s for s in f.ss}
                for s in f.ss: on(f, s, s.label in ('ta', 'ha', 'tc')); f.kill(s)
                view(f, 'a message on'); up(f); view(f, 'and a start')
                # a terminal goes back to before its long message, the one before the last
                for n, back in (('ta', 2), ('tc', 1)):
                    s = by[n]; rig.launch('claude', None, resume=s.id, transport='pty'); time.sleep(5); L.rewind(s, back); say(s, True); f.kill(s)
                view(f, 'rewound')
                # a headless one goes on from before a long message: a fork there. And from before its first.
                for n, at in (('ha', 3), ('ha', 1), ('hb', 2), ('ta', 1), ('ta', 3)):
                    s = by[n]; w = 'ask-%s-%02dx' % (n, at); ids = [i[2] for i in item_list(rig, s.id) if w in i[1]]
                    try:
                        k = S(rig, 'k%s%d' % (n[0] + n[1], at), 'stream'); k.id = rig.bus('launch.fork', {'sessionId': s.id, 'atMessageId': ids[0]})['sessionId']; k.sent = dict(s.sent); k.chat = s.chat[:s.chat.index(w)]; rig.settled(k.id); f.add(k, k.name); say(k); 
                        knew = [v for r in rig.requests() if 'said-%s-01x' % k.name in str(r['answer'].get('text')) for c, d in r['turns'] for v in words(c, d)]; say_(knew == k.chat[:-1], 'forked at %s: its Claude knows what was before' % w, knew)
                    except Exception as e: print('  fork at', w, ids, repr(e)[:200])
                view(f, 'forked'); gone = by['tb']; f.ss.remove(gone); print('  delete', forget(rig, gone.id)); up(f); import_all(rig); time.sleep(1); view(f, 'deleted'); say_(gone.id not in lists_of(rig), 'deleted stays gone'); finds(f, 'deleted')
                rig.stop(); rig.drop_chats(); rig.start(); import_all(rig); time.sleep(2); view(f, 'empty chats.db')
            if mode == 'back':
                import_all(rig)
                for s in f.ss[:4]: on(f, s); f.kill(s)
                view(f, 'new'); rig.stop(); old = os.environ.get('H_BACK', 'f2'); use(old); rig.start(); time.sleep(1); view(f, old + ' again'); import_all(rig); time.sleep(1); view(f, old + ', import'); finds(f, old); print('  says', [x for x in open(rig.root + '/serve.log', errors='replace').read().splitlines() if 'chats' in x.lower() and ('newer' in x or 'version' in x or 'WARN' in x or 'ERROR' in x)][-4:])
                for s in f.ss[:6]: on(f, s); f.kill(s)
                view(f, old + ', a message on'); up(f); view(f, old + ', a start'); rig.stop(); use(b); rig.start(); import_all(rig); time.sleep(1); view(f, 'new again'); finds(f, 'new again'); rig.stop(); rig.drop_chats(); rig.start(); import_all(rig); time.sleep(2); view(f, 'empty chats.db')
            f.out['N'] = f.N; f.out['chat'] = {s.label: s.chat for s in f.ss}; panics(rig); json.dump(f.out, open('%s/%s-%s.%s.json' % (STATE, mode, older, b), 'w'))
        finally: rig.close(); shutil.rmtree(rig.root, ignore_errors=True)
