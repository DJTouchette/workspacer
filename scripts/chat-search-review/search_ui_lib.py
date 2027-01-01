"""Chats to search from the apps: a long stopped one that went on outside of Workspacer, one that runs, one with a subagent."""
import urllib.parse, datetime, glob, uuid
from rig import *; import search_oracle as o
LONG = 3400


def rows(rig, id, cwd, texts, start=None):
    """Appends (who, text) to Claude's transcript of `id` as the CLI writes it."""
    path = glob.glob(rig.home + '/.claude/projects/*/%s.jsonl' % id)[0]
    old = [json.loads(l) for l in open(path)]; last = [r['uuid'] for r in old if r.get('uuid')][-1]
    base = next(r for r in old if r.get('type') == 'user')
    at = start or datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(seconds=10 * len(texts) + 60)
    with open(path, 'a') as f:
        for n, (who, text) in enumerate(texts):
            u = str(uuid.uuid4())
            r = {k: base[k] for k in ('cwd', 'sessionId', 'version', 'gitBranch', 'userType', 'isSidechain') if k in base}
            r.update(parentUuid=last, uuid=u, type=who, timestamp=(at + datetime.timedelta(seconds=10 * n)).strftime('%Y-%m-%dT%H:%M:%S.000Z'))
            r['message'] = {'role': 'user', 'content': text} if who == 'user' else {'id': 'msg_' + u[:12], 'type': 'message', 'role': 'assistant', 'model': 'claude-sonnet-4-6', 'content': [{'type': 'text', 'text': text}], 'stop_reason': 'end_turn', 'usage': {'input_tokens': 1, 'output_tokens': 1}}
            f.write(json.dumps(r) + '\n'); last = u


def long_texts(n=LONG):
    """Markers by how many messages from the end; `common` in every message; the same words again and again."""
    out = []
    for i in range(n):
        back = n - i; who = 'user' if i % 2 == 0 else 'assistant'
        t = 'common filler number%dx about nothing' % back
        if back in (10, 500, 1500, 2500, 3300): t = 'Here the marker walrus%sx is said once' % {10: 'ten', 500: 'fiveh', 1500: 'fifteenh', 2500: 'twentyfiveh', 3300: 'thirtythreeh'}[back]
        if back in (40, 41, 300, 301, 302, 700, 701): t = 'please rerun the otter suite'
        out.append((who, t))
    return out


def make(name, subagent=True, cls=Rig, n=LONG):
    rig = cls(name); rig.start(); ids = {}
    for k in ('long', 'live', 'sub'): os.makedirs(rig.project + '/' + k, exist_ok=True)
    c = json.load(open(rig.home + '/.claude.json'))
    for k in ('long', 'live', 'sub'): c['projects'][rig.project + '/' + k] = {'hasTrustDialogAccepted': True}
    json.dump(c, open(rig.home + '/.claude.json', 'w'))
    ids['long'] = rig.launch('claude', 'SAY first answer badger', cwd=rig.project + '/long')
    ids['live'] = rig.launch('codex', 'SAY the live heron speaks', cwd=rig.project + '/live')
    if subagent:
        ids['sub'] = rig.launch('claude', 'CALL Agent {"description": "look about", "prompt": "SAY the child lemur reports", "subagent_type": "general-purpose"}\nSAY parent is done', cwd=rig.project + '/sub')
    for k, w in dict(long='badger', live='heron', **({'sub': 'parent is done'} if subagent else {})).items(): assert rig.has(ids[k], w, 60), (k, rig.chat(ids[k]))
    rig.settled(ids['long']); rig.end(ids['long']); rows(rig, ids['long'], rig.project + '/long', long_texts(n))
    time.sleep(1); rig.http('GET', '/search?q=walrus'); print('indexed', o.until_indexed(rig, 90), flush=True)
    return rig, ids
