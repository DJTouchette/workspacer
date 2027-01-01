"""Shared by hidden/*.py: sessions an older build made, looked at with a newer
one. `use(build)` picks the build of the next start."""
import os, sys
os.environ.setdefault('COV_ROOTS', '/home/user/rev/roots/hidden')
sys.path.insert(0, '/home/user/rev/clara')
import clib
from clib import *
NEXT = os.environ.get('H_NEXT', 'p4'); OLDER = os.environ.get('H_OLDER', 'c27')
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
