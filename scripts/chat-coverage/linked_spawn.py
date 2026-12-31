#!/usr/bin/env python3
"""An agent on A starts one on linked machine B, and is told what it said:
running, with B killed and started while the child works, with A killed, and
with the link away when the child ends.   linked_spawn.py [provider ...]"""
from linked_lib import *

providers = sys.argv[1:] or PROVIDERS
pair = Pair('spawn-' + providers[0]); a, b = pair.a, pair.b
check = Checks('spawn-' + '-'.join(providers))
SCHEMA = {'type': 'object', 'required': ['verdict'], 'properties': {'verdict': {'type': 'string'}}}


def spawn(parent, provider, word, slow=0, **more):
    """The parent calls spawn_agent; (child id, what the tool said)."""
    # No tool: a worker on another machine never gets full access, and would wait.
    task = 'task-%s\n%sSAY report-%s\nSAY ```wks-result\nSAY {"verdict": "%s"}\nSAY ```' % (word, 'SLOW %d\n' % slow if slow else '', word, word)
    args = dict({'hub': 'b', 'cwd': b.project, 'provider': provider, 'message': task, 'label': 'child-' + word, 'skipPermissions': True}, **more)
    if provider == 'acp': args['acpAgent'] = 'oc'
    known = {r['sessionId'] for r in b.bus('sessions.snapshots')}
    a.say(parent, 'CALL spawn_agent %s\nSAY spawned-%s' % (json.dumps(args), word))
    until(lambda: any(i['kind'] == 'assistant_text' and 'spawned-' + word in i['text'] for i in a.items(parent)), 60)
    result = next((i for i in reversed(a.items(parent)) if i['kind'] == 'tool_result'), {}).get('content')
    a.settled(parent)
    new = [r['sessionId'] for r in b.bus('sessions.snapshots') if r['sessionId'] not in known]
    return (new[0] if new else None), result if isinstance(result, str) else json.dumps(result)


def told(parent, word, wait=30):
    """What the parent got after it had spawned: the hub's message about the child."""
    def look():
        items = a.items(parent); at = max((n for n, i in enumerate(items) if 'spawned-' + word in str(i.get('text')) and i['kind'] == 'assistant_text'), default=0)
        return [i['text'] for i in items[at + 1:] if i['kind'] == 'user_message' and ('child-' + word in i['text'] or 'report-' + word in i['text'])]
    return until(look, wait) or []


def main():
    pair.start(); pair.known()
    parent = a.launch('claude', 'SAY ready'); a.has(parent, 'ready'); a.settled(parent)
    for provider in providers:
        def one(word, phase, during=None, slow=0, **more):
            child, answer = spawn(parent, provider, word, slow, **more)
            check.note('spawn_agent said', answer, provider, phase)
            if not child: check.note('NOT STARTED', answer, provider, phase); return None
            if during: during(child)
            got = told(parent, word)
            check('parent is told what the child said', lambda: (bool(got) and 'report-' + word in got[-1], got or 'nothing; the child: %s' % b.chat(child)[-2:]), provider, phase)
            check.note('told', got, provider, phase)
            if more.get('resultSchema'): check('result by schema', lambda: (bool(got) and '"verdict"' in got[-1] and 'resultError' not in got[-1] and 'did not' not in got[-1], got), provider, phase)
            check('told once', lambda: (len(told(parent, word, 5)) == 1, '%d messages' % len(told(parent, word, 1))), provider, phase)
            a.settled(parent)
            return child
        if provider == 'codex':
            child, answer = spawn(parent, 'codex', 'apikey')
            check('starts with an API key as login', lambda: (bool(child), answer), provider, 'running')
            codex_login(b, 'account')
        child = one('plain%s' % provider, 'running', resultSchema=SCHEMA)
        if not child: continue
        check('parent reads the child with get_conversation', lambda: holds(a.mcp_call('get_conversation', {'sessionId': child, 'hub': 'b', 'lastMessage': True})[1], 'report-plain'), provider, 'running')
        if provider == 'claude':
            word = 'progress'
            a.say(parent, 'CALL spawn_agent %s\nSAY spawned-progress' % json.dumps({'hub': 'b', 'cwd': b.project, 'provider': provider, 'label': 'child-progress',
                'message': 'CALL report_progress {"note": "halfway-word"}\nSAY report-progress'}))
            got = until(lambda: next((b.chat(r['sessionId']) for r in b.bus('sessions.snapshots') if 'report-progress' in str(b.chat(r['sessionId'])[-1:])), None), 40)
            check('report_progress reaches the parent', lambda: (bool(until(lambda: 'halfway-word' in str([i for i in a.items(parent)][-3:]) and 'halfway-word' in str(told(parent, word, 1)), 10)), 'the child: %s' % (got and [t for k, t in got[1:]])), provider, 'running')
            a.settled(parent)
        def b_dies(_): time.sleep(2); b.kill(); b.start(); pair.linked()
        one('bdies%s' % provider, 'B restarted', b_dies, 12, resultSchema=SCHEMA)
        def b_away(_): time.sleep(1); b.kill(); time.sleep(14); b.start(); pair.linked()
        one('baway%s' % provider, 'ended, B down', b_away, 8, resultSchema=SCHEMA)
        def a_dies(_): time.sleep(2); a.kill(); time.sleep(12); a.start(); pair.linked()
        one('adies%s' % provider, 'ended, A down', a_dies, 8, resultSchema=SCHEMA)
        for r in b.bus('sessions.snapshots'):
            if r.get('mode') != 'stopped': b.end(r['sessionId'])


if __name__ == '__main__':
    try: main()
    finally: check.save(); pair.close()
