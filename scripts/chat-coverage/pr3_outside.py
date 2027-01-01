#!/usr/bin/env python3
"""More with a conversation begun in a terminal: fork and undo in its old
part, the original used on, archived or deleted, several copies of it.
pr3_outside.py claude|codex"""
import handoff_outside as O
from handoff_outside import *
rig = O.rig = Rig('pr3-outside-' + provider); rig.who = provider
c = rig.check


def said(id): return [w for k, t in rig.chat(id) for n in range(1, 30) for w in ('ask-%d-mango' % n, 'said-%d-kiwi' % n) if k in ('user_message', 'assistant_text') and str(t).startswith(w)]
def fork(id, n=None):
    p = {'sessionId': id}
    if n:
        i = next(i for i in rig.items(id) if i['kind'] == 'user_message' and i['text'].startswith('ask-%d-' % n)); p['atMessageId'] = i.get('uuid') or i.get('message_id')
    r = rig.tried(lambda: rig.bus('launch.fork', p)); ok = isinstance(r, dict) and r.get('sessionId'); c('fork%s' % (' at %d' % n if n else ''), lambda: (bool(ok), r))
    if ok: rig.settled(ok); time.sleep(1)
    return ok
def turn(id, n, has=('said-1-kiwi',), lacks=()):
    at = len(rig.requests()); r = rig.tried(lambda: rig.say(id, ask(n))); ok = c('turn %d' % n, lambda: (rig.has(id, 'said-%d-kiwi' % n, 30), [r, rig.chat(id)[-2:]])); rig.settled(id)
    if ok: c('turn %d: memory' % n, lambda: (rig.heard(at, 'ask-%d-' % n, *has) and not any(rig.heard(at, 'ask-%d-' % n, l) for l in lacks), ''))
def is_(id, *w): c('chat', lambda: (said(id) == list(w), said(id))); c('hand-off', lambda: in_order(rig.brief(id)[2], *w))


def main():
    conf = rig.home + '/.claude.json'; v = json.load(open(conf)); v['theme'] = 'dark'; json.dump(v, open(conf, 'w'))
    rig.start(); rig.phase = 'terminal'
    go = ['claude', '--dangerously-skip-permissions', '--model', 'sonnet'] if provider == 'claude' else ['codex', '--yolo']
    terminal(*go, ask(1), until='tool-1-ran', send=[('ask-2-mango SAY', 'ask-2-mango')])
    was = files(); c('one file', lambda: (len(was) == 1, list(was))); path = list(was)[0]
    o = rig.bus('sessions.outside', {})['conversations'][0]
    cont = lambda: (lambda r: (rig.settled(r['sessionId']), time.sleep(1), r['sessionId'])[2])(rig.bus('launch.continueOutside', {'provider': provider, 'id': o['id'], 'skipPermissions': True}))
    a = cont(); old = said(a); rig.tell('old part', old); rig.phase = 'copy'
    turn(a, 3); is_(a, *old, *want(3)); f = fork(a); f and turn(f, 4, ('said-1-kiwi', 'said-3-kiwi')); f and is_(f, *old, *want(3, 4))
    g = fork(a, 2); g and is_(g, *want(1)); g and turn(g, 5, lacks=('said-3-kiwi',)); g and is_(g, *want(1, 5))
    if provider == 'codex':
        b = cont(); turn(b, 6); i = next(i for i in rig.items(b) if i['kind'] == 'user_message' and i['text'].startswith('ask-2-')); rig.tried(lambda: rig.bus('sessions.revert', {'sessionId': b, 'userMessageId': i.get('uuid') or i.get('message_id')})); time.sleep(1)
        rig.phase = 'undo in the old part'; is_(b, *want(1)); turn(b, 7, lacks=('said-6-kiwi',)); is_(b, *want(1, 7)); rig.restart(); rig.settled(b); is_(b, *want(1, 7)); rig.end(b); time.sleep(1); rig.restart(); is_(b, *want(1, 7)); is_(a, *old, *want(3))
        c('the original is as it was', lambda: (files()[path] == was[path], ''))
    rig.phase = 'original used on'
    use = lambda: subprocess.run(([*go, '--resume', o['id'], '-p', ask(8)] if provider == 'claude' else ['codex', 'exec', 'resume', o['id'], '--yolo', ask(8)]), env=rig.env(), cwd=rig.project, capture_output=True, timeout=90, text=True, stdin=subprocess.DEVNULL)
    r = use(); rig.tell('cli while the copies run', (r.stdout + r.stderr)[-150:])
    if 'active writer' in r.stderr:
        for x in (a, f, g): rig.end(x)
        r = use(); rig.tell('cli, all copies ended', (r.stdout + r.stderr)[-150:]); rig.resume(provider, a)
    rig.restart(); rig.settled(a); is_(a, *old, *want(3)); rig.end(a); time.sleep(1); rig.restart(); is_(a, *old, *want(3)); rig.tell('outside lists', rig.bus('sessions.outside', {})['conversations'])
    rig.resume(provider, a); turn(a, 9, ('said-1-kiwi', 'said-3-kiwi'), ('said-8-kiwi',)); is_(a, *old, *want(3, 9))
    d = rig.tried(cont); rig.tell('continued again', d)
    if not str(d).startswith('REFUSED'): turn(d, 10, ('said-8-kiwi',)); is_(d, *old, *want(8, 10)); rig.end(d)
    if provider == 'codex':
        rig.phase = 'original archived'; rig.end(a); r = subprocess.run(['codex', 'archive', o['id']], env=rig.env(), cwd=rig.project, capture_output=True, timeout=60, text=True, stdin=subprocess.DEVNULL); rig.tell('codex archive', [(r.stdout + r.stderr)[-200:], os.path.exists(path)])
        if os.path.exists(path): os.makedirs(rig.home + '/.codex/archived_sessions', exist_ok=True); shutil.move(path, rig.home + '/.codex/archived_sessions/' + os.path.basename(path))
        rig.restart(); is_(a, *old, *want(3, 9)); rig.resume(provider, a); turn(a, 11, ('said-1-kiwi', 'said-9-kiwi')); is_(a, *old, *want(3, 9, 11))
    rig.phase = 'original deleted, running'; 
    for p in glob.glob(rig.home + '/**/*' + o['id'] + '*.jsonl', recursive=True, include_hidden=True): rig.tell('deletes', p); os.remove(p)
    last = said(a); turn(a, 12); rig.phase = 'then ended, up'; rig.end(a); time.sleep(1); rig.restart(); last = said(a); rig.tell('chat', last); is_(a, *last)
    h = rig.tried(lambda: rig.bus('launch.fork', {'sessionId': a})); rig.tell('fork', h)
    if isinstance(h, dict): h = h['sessionId']; rig.settled(h); time.sleep(2); rig.tell('end of the fork', rig.chat(h)[-2:]); turn(h, 14)
    rig.resume(provider, a); rig.tell('resumed: mode, end of the chat', [rig.row(a).get('mode'), rig.chat(a)[-2:]]); turn(a, 13); rig.tell('the end', rig.chat(a)[-3:]); rig.tell('a second message', rig.tried(lambda: rig.say(a, 'ask-15-mango'))); time.sleep(3); rig.tell('the end', rig.chat(a)[-3:])
    c('chat has all before', lambda: (said(a)[:len(last)] == last, said(a))); c('hand-off has all', lambda: in_order(rig.brief(a)[2], *last))


if __name__ == '__main__':
    try: main()
    finally: rig.close()
