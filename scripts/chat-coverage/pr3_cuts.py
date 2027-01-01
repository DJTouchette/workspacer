#!/usr/bin/env python3
"""Forks and undos on top of each other, in their new, copied and imported
parts, over restarts.   pr3_cuts.py claude|codex [fork|undo|outside|clear|stopped] [pty]"""
import sys
from handoff_rig import *

provider = sys.argv[1]; parts = [a for a in sys.argv[2:] if a != 'pty'] or ['fork', 'undo', 'stopped', 'outside', 'clear']
MORE = {'transport': 'pty'} if 'pty' in sys.argv else {}


def ask(n): return 'ask-%d-mango\nTOOL echo tool-%d-ran\nSAY said-%d-kiwi' % (n, n, n)
def said(id): return [w for k, t in rig.chat(id) for n in range(1, 30) for w in ('ask-%d-mango' % n, 'said-%d-kiwi' % n) if k in ('user_message', 'assistant_text') and str(t).startswith(w)]
def want(*ns): return [w for n in ns for w in ('ask-%d-mango' % n, 'said-%d-kiwi' % n)]
def mid(id, n):
    i = next(i for i in rig.items(id) if i['kind'] == 'user_message' and i['text'].startswith('ask-%d-' % n)); return i.get('uuid') or i.get('message_id')


def turn(id, n, has=(), lacks=()):
    """One more turn; its agent's memory has `has` and lacks `lacks`."""
    at = len(rig.requests()); r = rig.tried(lambda: rig.say(id, ask(n)))
    ok = rig.check('turn %d' % n, lambda: (rig.has(id, 'said-%d-kiwi' % n, 40), [r, rig.chat(id)[-3:]])); rig.settled(id)
    if ok and (has or lacks):
        asked = [r for r in rig.requests(at) if any('ask-%d-' % n in t for _, t in r['turns'])]
        text = json.dumps(asked[0]['turns']) if asked else ''
        got = {k: 'said-%d-kiwi' % k in text for k in (*has, *lacks)}
        rig.check('turn %d: the agent knows %s, not %s' % (n, has, lacks), lambda: (got == {**{k: True for k in has}, **{k: False for k in lacks}}, got))


def all_readers(id, *ns, gone=()):
    rig.check('chat is %s' % (ns,), lambda: (said(id) == want(*ns), said(id)))
    calls = [i for i in rig.items(id) if i['kind'] in ('tool_use', 'tool_result')]
    rig.check('one call and one result a turn', lambda: (len(calls) == 2 * len(ns), [(i['kind'], str(i.get('input') or i.get('content'))[:60]) for i in calls]))
    rig.check('hand-off %s' % (ns,), lambda: in_order(rig.brief(id)[2], *want(*ns)))
    whole = rig.brief(id)[2]; rig.check('hand-off without what was taken back', lambda: (not [n for n in gone if 'said-%d-kiwi' % n in whole], ''))
    for n in ns: rig.check('search %d' % n, lambda: holds(rig.bus('sessions.search', {'query': 'said-%d-kiwi' % n}), id))
    for n in gone: rig.check('search lacks %d' % n, lambda: (id not in json.dumps(rig.bus('sessions.search', {'query': 'said-%d-kiwi' % n})), ''))
    rig.check('mcp', lambda: in_order(rig.mcp_call('get_conversation', {'sessionId': id})[1], *want(*ns)))


def fork(id, before=None):
    p = {'sessionId': id}
    if before: p['atMessageId'] = mid(id, before)
    r = rig.tried(lambda: rig.bus('launch.fork', p)); ok = isinstance(r, dict) and r.get('sessionId')
    rig.check('fork%s starts' % (' at %d' % before if before else ''), lambda: (bool(ok), r))
    if ok: rig.settled(ok); time.sleep(1); rig.cuts[ok] = 0
    return ok


def undo(id, n):
    r = rig.tried(lambda: rig.bus('sessions.revert', {'sessionId': id, 'userMessageId': mid(id, n)})); time.sleep(1)
    rig.tell('undo %d' % n, r); return r


def four(k=4):
    id = rig.launch(provider, ask(1), **MORE); rig.has(id, 'said-1-kiwi'); rig.settled(id)
    for n in range(2, k + 1): turn(id, n)
    return id


def forks():
    rig.phase = 'fork of a fork'; id = four(3)
    a = fork(id); turn(a, 4, (1, 2, 3)); b = fork(a); turn(b, 5, (1, 4)); d = fork(b, 2); d and turn(d, 6, (1,), (2, 3, 4, 5)); e = fork(b, 5); e and turn(e, 7, (1, 4), (5,))
    unsaid = fork(b)  # nothing is said in it
    f = rig.tried(lambda: rig.bus('launch.fork', {'sessionId': unsaid})); rig.tell('a fork of a fork nothing was said in', f)
    rows = [(a, 1, 2, 3, 4), (b, 1, 2, 3, 4, 5), (unsaid, 1, 2, 3, 4, 5)] + ([(d, 1, 6)] if d else []) + ([(e, 1, 2, 3, 4, 7)] if e else [])
    for r in rows: all_readers(*r)
    rig.phase = 'forks, killed+up'; rig.restart(); [rig.settled(r[0]) for r in rows]
    for r in rows: all_readers(*r)
    turn(b, 8, (1, 4, 5)); g = fork(b, 4) if provider == 'claude' else fork(b, 8); g and turn(g, 9, (1,), (8,))
    rig.phase = 'forks, stopped+up'; [rig.end(r[0]) for r in rows]; time.sleep(1); rig.restart()
    for r in rows[1:3]: all_readers(*(r if r[0] != b else (*r, 8)))
    rig.phase = 'forks, resumed'; rig.resume(provider, b); turn(b, 10, (1, 4, 5, 8)); all_readers(b, 1, 2, 3, 4, 5, 8, 10)
    rig.resume(provider, unsaid); turn(unsaid, 11, (1, 4, 5)); all_readers(unsaid, 1, 2, 3, 4, 5, 11)


def undos():
    rig.phase = 'undo twice'; id = four(4)
    undo(id, 4); undo(id, 3); all_readers(id, 1, 2, gone=(3, 4)); turn(id, 5, (1, 2), (3, 4))
    a = fork(id); a and turn(a, 6, (1, 2, 5), (3, 4))
    rig.phase = 'undo, fork, killed+up'; rig.restart(); rig.settled(id); rig.settled(a)
    all_readers(id, 1, 2, 5, gone=(3, 4)); all_readers(a, 1, 2, 5, 6, gone=(3, 4))
    rig.phase = 'undo in the fork, old part'; undo(a, 2); all_readers(a, 1, gone=(2, 3, 4, 5, 6)); turn(a, 7, (1,), (2, 5, 6)); all_readers(id, 1, 2, 5, gone=(3, 4))
    rig.phase = 'undo, stopped+up'; rig.end(a); rig.end(id); time.sleep(1); rig.restart(); all_readers(a, 1, 7, gone=(2, 5, 6)); all_readers(id, 1, 2, 5)
    rig.phase = 'undo, resumed'; rig.resume(provider, id); undo(id, 5); turn(id, 8, (1, 2), (5,)); all_readers(id, 1, 2, 8, gone=(5,))
    rig.phase = 'undo of the first'; undo(id, 1); rig.tell('chat', said(id)); turn(id, 9, (), (1, 2, 8)); all_readers(id, 9, gone=(1, 2, 8))
    rig.restart(); rig.settled(id); all_readers(id, 9, gone=(1, 2, 8)); rig.end(id); time.sleep(1); rig.restart(); all_readers(id, 9, gone=(1, 2, 8))


def stopped():
    rig.phase = 'stopped'; id = four(3); rig.end(id); time.sleep(1); rig.restart()
    a = fork(id); a and turn(a, 4, (1, 2, 3)); a and all_readers(a, 1, 2, 3, 4)
    b = fork(id, 2); b and turn(b, 5, (1,), (2, 3)); b and all_readers(b, 1, 5)
    rig.phase = 'respawn_with'
    for who in (id, a):
        r = rig.tried(lambda: rig.mcp_call('respawn_with', {'sessionId': who, 'amendment': 'SAY amended-kiwi'})); rig.tell('respawn_with', r)
        new = re_(r'"sessionId": ?"([^"]+)"', str(r)); rig.check('has the first task', lambda: (bool(new) and rig.has(new, 'amended-kiwi') and 'ask-1-mango' in rig.chat(new)[0][1], new and rig.chat(new)))
    rig.phase = 'files gone'; a and rig.end(a); time.sleep(1); rig.lose(provider); rig.restart()
    all_readers(id, 1, 2, 3); a and all_readers(a, 1, 2, 3, 4)
    for before in (None, 2):
        p = {'sessionId': id}; before and p.update(atMessageId=mid(id, before)); rig.tell('fork (before %s) without files' % before, rig.tried(lambda: rig.bus('launch.fork', p)))
    r = rig.tried(lambda: rig.mcp_call('respawn_with', {'sessionId': id, 'amendment': 'SAY again-kiwi'})); new = re_(r'"sessionId": ?"([^"]+)"', str(r)); rig.check('respawn_with without files', lambda: (bool(new) and rig.has(new, 'again-kiwi'), r))
    at = len(rig.requests()); rig.tell('resume without files', rig.tried(lambda: rig.launch(provider, ask(6), resume=a))); time.sleep(12); rig.tell('its chat', rig.chat(a)); rig.tell('row', {k: rig.row(a).get(k) for k in ('mode', 'stop_reason', 'end_reason', 'error')})
    rig.check('its chat has the old part', lambda: (said(a)[:8] == want(1, 2, 3, 4), said(a)))


def re_(pattern, text):
    import re
    m = re.search(pattern, text.replace('\\"', '"')); return m and m.group(1)


def cli(text, *argv):
    """The CLI without a screen, outside of Workspacer."""
    head = {'claude': ['claude', '--dangerously-skip-permissions', '--model', 'sonnet', *argv, '-p', text], 'codex': ['codex', 'exec', *argv, '--yolo', text]}[provider]
    r = subprocess.run(head, env=rig.env(), cwd=rig.project, capture_output=True, timeout=90, text=True, stdin=subprocess.DEVNULL); rig.tell('cli', (r.stdout + r.stderr)[-200:])


def own_id(id):
    if provider == 'claude': return id
    return json.load(open(rig.home + '/.workspacer/codex-threads/%s.json' % id))['thread_id']


def outside():
    """Used in Workspacer, then in a terminal, then in Workspacer again."""
    rig.phase = 'then in a terminal'; id = four(2); rig.end(id); time.sleep(1)
    o = own_id(id); rig.tell('its own id', o)
    cli(ask(3), *(['--resume', id] if provider == 'claude' else ['resume', o])); time.sleep(1)
    all_readers(id, 1, 2, 3)
    rig.resume(provider, id); turn(id, 4, (1, 2, 3)); all_readers(id, 1, 2, 3, 4)
    rig.phase = 'then again'; rig.end(id); time.sleep(1); rig.kill(); cli(ask(5), *(['--resume', id] if provider == 'claude' else ['resume', o])); rig.start()
    a = fork(id); a and turn(a, 6, (1, 3, 5)); a and all_readers(a, 1, 2, 3, 4, 5, 6)
    all_readers(id, 1, 2, 3, 4, 5); b = provider == 'claude' and fork(id, 3); b and turn(b, 7, (1, 2), (3, 4, 5)); b and all_readers(b, 1, 2, 7)


def clear():
    rig.phase = '/clear'; id = four(2); at = len(rig.requests()); rig.tell('said', rig.tried(lambda: rig.say(id, '/clear' if provider == 'claude' else '/new'))); time.sleep(4); rig.settled(id); rig.tell('chat', rig.chat(id)[-3:])
    if provider == 'codex': return
    turn(id, 3, (), (1, 2)); all_readers(id, 1, 2, 3)
    a = fork(id); a and turn(a, 4, (3,), (1,)); a and all_readers(a, 1, 2, 3, 4)
    b = fork(id, 3); b and all_readers(b, 1, 2); d = fork(id, 2); d and turn(d, 5, (1,), (2, 3)); d and all_readers(d, 1, 5)
    rig.phase = '/clear, killed+up'; rig.restart(); rig.settled(id); all_readers(id, 1, 2, 3); rig.end(id); time.sleep(1); rig.restart(); all_readers(id, 1, 2, 3)
    rig.resume(provider, id); turn(id, 6, (3,), (1,)); all_readers(id, 1, 2, 3, 6)


for part in parts:
    rig = Rig('pr3-cuts-%s-%s%s' % (provider, part, '-pty' * bool(MORE))); rig.who = provider; rig.cuts = {}
    try: rig.start(); {'fork': forks, 'undo': undos, 'stopped': stopped, 'outside': outside, 'clear': clear}[part]()
    except Exception as e: rig.check('the script', lambda: (False, traceback.format_exc()[-700:]))
    finally: rig.close()
