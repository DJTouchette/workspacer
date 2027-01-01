#!/usr/bin/env python3
"""Fork, undo, hand-off and another account over: chats of the older build,
a turn that runs, a deleted source, a compaction, a reaction.
pr3_more.py claude|codex [old|running|deleted|compact|react|account]"""
import sys
import rig as shared
from handoff_rig import *

provider = sys.argv[1]; parts = sys.argv[2:] or ['old', 'running', 'deleted', 'compact', 'react', 'account']
c = None
def ask(n): return 'ask-%d-mango\nTOOL echo tool-%d-ran\nSAY said-%d-kiwi' % (n, n, n)
def said(id): return [w for k, t in rig.chat(id) for n in range(1, 30) for w in ('ask-%d-mango' % n, 'said-%d-kiwi' % n) if k in ('user_message', 'assistant_text') and str(t).startswith(w)]
def want(*ns): return [w for n in ns for w in ('ask-%d-mango' % n, 'said-%d-kiwi' % n)]
def mid(id, n): i = next(i for i in rig.items(id) if i['kind'] == 'user_message' and i['text'].startswith('ask-%d-' % n)); return i.get('uuid') or i.get('message_id')
def turn(id, n, has=(), lacks=()):
    at = len(rig.requests()); r = rig.tried(lambda: rig.say(id, ask(n))); ok = rig.check('turn %d' % n, lambda: (rig.has(id, 'said-%d-kiwi' % n, 40), [r, rig.chat(id)[-3:]])); rig.settled(id)
    if ok and (has or lacks): text = json.dumps([r['turns'] for r in rig.requests(at) if any('ask-%d-' % n in t for _, t in r['turns'])][:1]); got = {k: 'said-%d-kiwi' % k in text for k in (*has, *lacks)}; rig.check('memory: %s, not %s' % (has, lacks), lambda: (got == {**{k: True for k in has}, **{k: False for k in lacks}}, got))
def is_(id, *ns): rig.check('chat is %s' % (ns,), lambda: (said(id) == want(*ns), said(id))); rig.check('hand-off is %s' % (ns,), lambda: in_order(rig.brief(id)[2], *want(*ns)))
def four(k=3):
    id = rig.launch(provider, ask(1)); rig.has(id, 'said-1-kiwi'); rig.settled(id)
    for n in range(2, k + 1): turn(id, n)
    return id
def fork(id, n=None):
    r = rig.tried(lambda: rig.bus('launch.fork', dict({'sessionId': id}, **({'atMessageId': mid(id, n)} if n else {})))); ok = isinstance(r, dict) and r.get('sessionId'); rig.check('fork%s starts' % (' at %d' % n if n else ''), lambda: (bool(ok), r))
    if ok: rig.settled(ok); time.sleep(1)
    return ok
def undo(id, n): r = rig.tried(lambda: rig.bus('sessions.revert', {'sessionId': id, 'userMessageId': mid(id, n)})); time.sleep(1); rig.tell('undo', str(r)[:120])


def old():
    new = shared.BIN; shared.BIN = os.environ['COV_OLD']; rig.start(); id = four(); ran = four(); f = rig.bus('launch.fork', {'sessionId': id})['sessionId']; rig.settled(f); turn(f, 4)
    if provider == 'codex': z = four(); undo(z, 3); turn(z, 5)
    rig.end(id); rig.end(f); time.sleep(1); rig.kill(); shared.BIN = new; rig.phase = 'updated'; rig.start(); time.sleep(1); rig.settled(ran)
    is_(id, 1, 2, 3); is_(f, 1, 2, 3, 4); is_(ran, 1, 2, 3)
    a = fork(ran, 2); a and turn(a, 6, (1,), (2, 3)); a and is_(a, 1, 6)
    b = fork(f); b and turn(b, 7, (1, 4)); b and is_(b, 1, 2, 3, 4, 7)
    if provider == 'codex':
        rig.phase = 'updated, undone before'; is_(z, 1, 2, 5); undo(ran, 3); turn(ran, 8, (1, 2), (3,)); is_(ran, 1, 2, 8); rig.end(z); rig.end(ran); time.sleep(1); rig.restart(); is_(z, 1, 2, 5); is_(ran, 1, 2, 8); rig.resume(provider, z); turn(z, 9, (1, 2, 5), (3,)); is_(z, 1, 2, 5, 9)
    else: d = fork(id, 3); d and turn(d, 9, (1, 2), (3,)); d and is_(d, 1, 2, 9)
    rig.resume(provider, f); turn(f, 10, (1, 4)); is_(f, 1, 2, 3, 4, 10)


def running():
    rig.start(); id = four(2); rig.say(id, 'ask-3-mango\nTOOL echo half-way; sleep 12\nSAY said-3-kiwi'); time.sleep(4); rig.phase = 'mid-turn'
    a = fork(id); rig.tell('a fork in the turn shows', a and rig.chat(a)[-4:])
    b = fork(id, 2); b and is_(b, 1); b and turn(b, 5, (1,), (2, 3)); d = fork(id, 3); d and is_(d, 1, 2)
    a and turn(a, 4, (1, 2)); a and rig.tell('it goes on', rig.chat(a)[-8:])
    rig.check('the source ends its turn', lambda: (rig.has(id, 'said-3-kiwi', 30), rig.chat(id)[-3:])); rig.settled(id); is_(id, 1, 2, 3)
    rig.phase = 'then killed+up'; before = {x: [(k, str(t)) for k, t in rig.chat(x)] for x in (id, a, b, d) if x}; rig.restart(); [rig.settled(x) for x in before]
    for x, was in before.items(): rig.check('chat as before', lambda: ([(k, str(t)) for k, t in rig.chat(x)] == was, [was[-4:], rig.chat(x)[-4:]]))
    for x in before: rig.end(x)
    time.sleep(1); rig.restart()
    for x, was in before.items(): rig.check('stopped: chat as before', lambda: ([(k, str(t)) for k, t in rig.chat(x)] == was, [was[-4:], rig.chat(x)[-4:]]))


def deleted():
    rig.start(); id = four(); a = fork(id); a and turn(a, 4); rig.end(id); time.sleep(1)
    rig.tell('forget', rig.tried(lambda: rig.bus('sessions.forget', {'sessionId': id}))); rig.phase = 'source deleted'; is_(a, 1, 2, 3, 4); rig.check('the source is gone', lambda: (rig.items(id) == [], rig.chat(id)))
    rig.tell('outside lists', rig.bus('sessions.outside', {})['conversations']); rig.end(a); time.sleep(1); rig.restart(); is_(a, 1, 2, 3, 4); rig.resume(provider, a); turn(a, 5, (1, 4)); is_(a, 1, 2, 3, 4, 5)
    rig.check('the source is gone', lambda: (rig.items(id) == [], rig.chat(id))); rig.tell('search', rig.bus('sessions.search', {'query': 'said-1-kiwi'})); rig.tell('outside lists', rig.bus('sessions.outside', {})['conversations']); rig.tell('fork of the deleted', rig.tried(lambda: rig.bus('launch.fork', {'sessionId': id})))


def compact():
    rig.start(); id = four(); rig.tell('compact', str(rig.tried(lambda: rig.bus('sessions.compact', {'sessionId': id}, timeout=120)))[:100]); time.sleep(4); rig.settled(id); turn(id, 4); is_(id, 1, 2, 3, 4)
    rig.phase = 'compacted'; a = fork(id, 2); a and turn(a, 5, (1,), (2, 3)); a and is_(a, 1, 5); b = fork(id, 4); b and is_(b, 1, 2, 3); b and turn(b, 6); b and is_(b, 1, 2, 3, 6)
    if provider == 'codex': undo(id, 4); is_(id, 1, 2, 3); undo(id, 2); is_(id, 1); turn(id, 7, (1,), (2, 3)); is_(id, 1, 7); rig.restart(); rig.settled(id); is_(id, 1, 7); rig.end(id); time.sleep(1); rig.restart(); is_(id, 1, 7)
    else: rig.restart(); [rig.end(x) for x in (a, b) if x]; time.sleep(1); a and is_(a, 1, 5); b and is_(b, 1, 2, 3, 6)


def react():
    rig.start(); id = four(2); m = [i for i in rig.items(id) if i['kind'] == 'assistant_text'][0]['message_id']; rig.http('POST', '/sessions/%s/react' % id, {'by': 'user', 'messageId': m, 'emoji': '👍'})
    look = lambda x: (lambda r: {k: v for k, v in r.items() if k != 'items' and '👍' in json.dumps(v, ensure_ascii=False)} or [i for i in r['items'] if '👍' in json.dumps(i, ensure_ascii=False)])(rig.http('GET', '/sessions/%s/conversation' % x)[1])
    live = look(id); rig.tell('reaction', live); rig.check('shown', lambda: (bool(live), live)); a = fork(id); rig.tell('in the fork', look(a))
    for phase in ('killed+up', 'stopped+up', 'files gone'):
        if phase == 'stopped+up': rig.end(id); time.sleep(1)
        rig.kill(); phase == 'files gone' and rig.lose(provider); rig.start(); rig.phase = phase; rig.check('shown', lambda: (look(id) == live, look(id)))


def account():
    if provider != 'claude': return
    home = rig.home + '/.claude-two'; os.makedirs(home); shutil.copy(rig.home + '/.claude/settings.json', home); shutil.copy(rig.home + '/.claude.json', home + '/.claude.json')
    rig.start(); two = rig.bus('profiles.add', {'name': 'Two', 'configDir': home}); two = (two.get('profile') or two).get('id') or next(x['id'] for x in rig.bus('profiles.list', {})['profiles'] if x['name'] == 'Two')
    id = four(); a = fork(id, 3); turn(a, 4, (1, 2), (3,)); b = fork(id); rig.phase = 'moved'
    for x in (a, b, id): rig.tell('endAndResume', rig.tried(lambda: rig.bus('sessions.endAndResume', {'sessionId': x, 'profileId': two}, timeout=120))); time.sleep(1); rig.settled(x)
    is_(a, 1, 2, 4); turn(a, 5, (1, 2, 4), (3,)); is_(a, 1, 2, 4, 5); turn(id, 6, (1, 2, 3)); is_(id, 1, 2, 3, 6); d = fork(id); d and turn(d, 7, (1, 3, 6)); is_(b, 1, 2, 3); turn(b, 8, (1, 2, 3)); is_(b, 1, 2, 3, 8)
    shutil.rmtree(rig.home + '/.claude/projects'); rig.phase = 'moved, old account gone'; rig.restart(); [rig.settled(x) for x in (a, id)]; is_(a, 1, 2, 4, 5); rig.end(a); time.sleep(1); rig.restart(); is_(a, 1, 2, 4, 5); rig.resume(provider, a); turn(a, 9, (1, 2, 4, 5)); is_(a, 1, 2, 4, 5, 9)


for part in parts:
    rig = Rig('pr3-more-%s-%s' % (provider, part)); rig.who = '%s %s' % (provider, part)
    try: {'old': old, 'running': running, 'deleted': deleted, 'compact': compact, 'react': react, 'account': account}[part]()
    except Exception as e: rig.check('the script', lambda: (False, traceback.format_exc()[-700:]))
    finally: shared.BIN = os.environ.get('COV_BIN', shared.BIN); rig.close()
