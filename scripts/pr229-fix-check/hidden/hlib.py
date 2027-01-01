"""Shared by hidden/*.py: sessions an older build made, looked at with a newer
one. `use(build)` picks the build of the next start."""
import os, sys
os.environ.setdefault('COV_ROOTS', '/home/user/rev/roots/hidden')
sys.path.insert(0, '/home/user/rev/clara')
import clib
from clib import *
NEXT = os.environ.get('H_NEXT') or os.path.basename(os.environ.get('COV_BIN', 'p4')); OLDER = os.environ.get('H_OLDER', 'c27')
def use(b): rig_module.BIN = '/home/user/rev/bin/' + b


def sql(rig, q, *a, db='state', write=False):
    c = sqlite3.connect(rig.root + '/data/%s.db' % db, timeout=20); c.row_factory = sqlite3.Row
    try:
        r = [dict(x) for x in c.execute(q, a)]
        if write: c.commit()
        return r
    finally: c.close()


def rows(rig):
    have = {r['name'] for r in sql(rig, 'pragma table_info(sessions)')}; cols = [c for c in ('id', 'config_root', 'created_at', 'last_event_at', 'transport', 'transcript_path', 'earlier_transcripts', 'user_prompt_count', 'transcript_copy') if c in have]
    return {r['id']: r for r in sql(rig, 'select %s from sessions order by created_at' % ','.join(cols))}


def show(rig, names, when=''):
    """Each row: whose it is, its root, its files and what its chat has."""
    short = lambda p: names.get(os.path.basename(str(p))[:-6], os.path.basename(str(p))[:8]); listed = lists(rig); print('  -- rows %s (%s)' % (when, os.path.basename(rig_module.BIN)))
    for id, r in rows(rig).items():
        print('     %-7s root=%-5s at=%s %s in=%s earlier=%s n=%s live=%s history=%s %s' % (names.get(id, id[:8]), 'NULL' if r['config_root'] is None else 'set', r['created_at'] % 10000, r['transport'], short(r['transcript_path']), [short(p) for p in json.loads(r.get('earlier_transcripts') or '[]')], r['user_prompt_count'], id in listed['live'], id in listed['history'], chat_words(rig, id)), flush=True)


def lists(rig):
    h = []; before = None
    while True:
        s, page = rig.http('GET', '/history?limit=200' + ('&before=' + before if before else ''))
        if s != 200: print('history says', s, page); break
        h += [r.get('session_id') or r.get('id') for r in page['sessions']]; before = page.get('next')
        if not before: break
    return {'live': [r['session_id'] for r in rig.http('GET', '/sessions?include_archived=true&include_empty=true')[1]], 'history': h}


def chat_words(rig, id): return [w for k, t in rig.chat(id) for w in words(k, str(t))]
def notices(rig, id): return [t for k, t in rig.chat(id) if 'may be missing' in str(t)]
def forget(rig, id): return rig.http('POST', '/sessions/%s/forget' % id)


def import_all(rig, wait=60):
    """An older build saves no Claude chats and has nothing to import."""
    if not isinstance(rig.http('GET', '/chats/import')[1], dict): return
    rig.http('POST', '/chats/import'); time.sleep(.5); end = time.time() + wait
    while time.time() < end and rig.http('GET', '/chats/import')[1].get('running'): time.sleep(.3)


def left(rig, *ws):
    """Files under the data folder that hold one of the words."""
    out = []
    for d, _, fs in os.walk(rig.root + '/data'):
        for f in fs:
            try: b = open(d + '/' + f, 'rb').read()
            except OSError: continue
            out += [(os.path.relpath(d + '/' + f, rig.root), w) for w in ws if w.encode() in b]
    return out


def panics(rig):
    n = open(rig.root + '/serve.log', errors='replace').read().count('panicked'); return say_(n == 0, 'no panic', n)


def keys(rig, id, text):
    """Typed in the terminal itself: an older build takes none of Workspacer's
    messages for a terminal it holds for stopped."""
    for part in (text, '\r'):
        r = rig.http('POST', '/sessions/%s/input' % id, {'text': part, 'newline': False}); time.sleep(.5)
    return r


def typed(s, expect=True, **k):
    """A prompt by way of the terminal; true when the agent answered."""
    w, text = s.prompt(); keys(s.rig, s.id, 'ask-%s \\' % w); keys(s.rig, s.id, 'SAY said-%s' % w); s.mem += ['ask-' + w, 'said-' + w]; s.chat += ['ask-' + w, 'said-' + w]
    return say_(bool(until(lambda: any(r['answer'].get('text') == 'said-' + w for r in s.rig.requests()), 20)), '%s: answered %s typed' % (s.name, w))


def events(rig, N): return [(N.get(e['session_id'], e['session_id'][:6]), e['event_type'], N.get(os.path.basename(str(json.loads(e['payload_json']).get('transcript_path')))[:-6]), json.loads(e['payload_json']).get('source') or json.loads(e['payload_json']).get('reason')) for e in sql(rig, "select * from events where event_type in ('SessionStart','UserPromptSubmit','SessionEnd') order by id")]
def name_all(rig, N):
    for i in rig.files(): N.setdefault(i, 'x-' + i[:4])
    print({N[k]: v for k, v in rig.files().items()})


def global_hooks(rig):
    """Hooks for every Claude of this home, as versions before 0.17x (and
    `claudemon init`) put them into ~/.claude/settings.json; without our tag, so
    that a start does not take them out again."""
    p = rig.home + '/.claude/settings.json'; doc = json.load(open(p))
    cmd = "curl -s --noproxy '*' -X POST -H 'Content-Type: application/json' --data-binary @- http://127.0.0.1:%d/hook >/dev/null" % rig.hook
    doc['hooks'] = {e: [{'hooks': [{'type': 'command', 'command': cmd}]}] for e in ('SessionStart', 'SessionEnd', 'UserPromptSubmit', 'Stop')}; json.dump(doc, open(p, 'w'))


def rules(rig, ss, N, when, byhand=()):
    """What holds after an update whatever the older build did with a /clear.
    ss: the terminals, each with all that was really said in it (`chat`).
    No chat has another's words, none stands in two sessions, what a terminal's
    chat lacks is said there (once; only asked for with H_NOTICE=1, as #229 has
    no notice), and every session is listed."""
    R, L = rows(rig), lists(rig); chats = {i: chat_words(rig, i) for i in R}; mine = {s.id: s for s in ss}
    for s in ss:
        got = chats.get(s.id, []); foreign = [w for w in got if w not in s.chat]; lost = [w for w in s.chat if w not in got]; n = len(notices(rig, s.id))
        say_(not foreign, "%s %s: nobody else's words" % (when, s.name), foreign)
        say_(got == [w for w in s.chat if w in got], '%s %s: once and in order' % (when, s.name), got)
        if lost: print('     %s %s lacks %s, notices %d' % (when, s.name, lost, n))
        if os.environ.get('H_NOTICE'): say_(n == (1 if lost else 0), '%s %s: %s' % (when, s.name, 'says that something is missing' if lost else 'says nothing of missing parts'), 'lost %s, notices %d' % (lost, n))
    for i in R: say_(i in L['history'] and i in L['live'], '%s: %s is listed' % (when, N.get(i, i[:8])), 'History %s, sessions %s' % (i in L['history'], i in L['live']))
    at = {}
    for i, ws in chats.items():
        for w in set(ws): at.setdefault(w, []).append(N.get(i, i[:8]))
    say_(not any(len(v) > 1 for v in at.values()), '%s: no words in two sessions' % when, {w: v for w, v in at.items() if len(v) > 1})
    nowhere = [w for s in ss for w in s.chat if w not in at]; print('     in no session at all:', nowhere) if nowhere else None
    return chats


def deleted_alone(rig, gone, N, was, when=''):
    """Deletes one session: all others stay as they were, and it stays gone."""
    before = set(rows(rig)); r = forget(rig, gone); say_(r[0] == 200, '%sdelete %s' % (when, N.get(gone)), r); rig.restart(); import_all(rig); R, L = rows(rig), lists(rig)
    say_(gone not in R and gone not in L['history'], '%s%s is gone' % (when, N.get(gone)))
    for i in before - {gone}: cp = R.get(i) and R[i]['transcript_copy']; say_(i in R and i in L['history'] and chat_words(rig, i) == was[i] and (not cp or os.path.exists(json.loads(cp)['copy'])), '%s%s deleted: %s is as it was' % (when, N.get(gone), N.get(i, i[:8])), chat_words(rig, i))


def last(rig, s, when):
    """lastMessage and `logs --last` give the last reply, not the notice."""
    said = [w for w in chat_words(rig, s.id) if w.startswith('said')][-1:]; a = str(rig.mcp_call('get_conversation', {'sessionId': s.id, 'lastMessage': True})[1]); b = rig.cli('logs', s.id, '--last'); b = b.stdout + b.stderr
    for n, x in (('lastMessage', a), ('logs --last', b)): say_(said and said[0] in x, '%s: %s is the last reply' % (when, n), x[-300:])
