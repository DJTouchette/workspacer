#!/usr/bin/env python3
"""Juno on both machines: ask and tell over the link, and what each learns of
the other's sessions of every provider; then after both were killed.
linked_juno.py [provider of B's sessions ...]"""
from linked_lib import *

providers = sys.argv[1:] or ['codex', 'copilot', 'antigravity', 'pi']
pair = Pair('juno'); a, b = pair.a, pair.b
check = Checks('juno')


def tell(rig, juno, text, mark):
    """The user's message to that machine's Juno; its answer."""
    rig.say(juno, text + '\nSAY ' + mark); rig.has(juno, mark); rig.settled(juno)
    return next((i for i in reversed(rig.items(juno)) if i['kind'] == 'tool_result'), {}).get('content')


def round(phase, ja, jb, ids):
    n = phase.replace(' ', '')
    got = tell(a, ja, 'CALL ask_peer_lookout {"hub": "b", "question": "what about answer kiwi"}', 'asked-' + n)
    text = got if isinstance(got, str) else json.dumps(got)
    check.note('ask_peer_lookout answered', text, '', phase)
    for provider, id in ids.items():
        check('ask_peer_lookout names the session', lambda: holds(text, id), provider, phase)
        check('ask_peer_lookout has its last reply', lambda: holds(text, 'answer-%s-kiwi' % provider), provider, phase)
    before = len(b.items(jb))
    got = tell(a, ja, 'CALL tell_peer_lookout {"hub": "b", "text": "peer-word-%s"}' % n, 'told-' + n)
    check('tell_peer_lookout said it was delivered', lambda: holds(got if isinstance(got, str) else json.dumps(got), 'delivered', 'true'), '', phase)
    check('B Juno got it, as peer data', lambda: (bool(until(lambda: [i for i in b.items(jb)[before:] if 'peer-word-' + n in i.get('text', '')], 60)), b.chat(jb)[-3:]), '', phase)
    b.settled(jb); check.note('B Juno saw', [i.get('text') for i in b.items(jb)[before:]][:3], '', phase)
    def read():
        try: r = a.bus('hub:b/sessions.conversation', {'sessionId': jb}); return holds(json.dumps(r), 'peer-word-' + n)
        except Exception as e: return False, str(e)
    check('A may read B Juno\'s chat', read, '', phase)
    # What Juno on A learns of B's session by reading it.
    for provider, id in ids.items():
        got = tell(a, ja, 'CALL get_conversation {"hub": "b", "sessionId": "%s", "lastMessage": true}' % id, 'read-%s-%s' % (provider, n))
        check('A Juno reads B session (get_conversation)', lambda: holds(got if isinstance(got, str) else json.dumps(got), 'answer-%s-kiwi' % provider), provider, phase)
        for name in ('ask_fork', 'catch_up_lineage'):
            args = {'sessionId': 'hub:b/' + id, 'question': 'x'} if name == 'ask_fork' else {'sessionId': 'hub:b/' + id}
            got = tell(a, ja, 'CALL %s %s' % (name, json.dumps(args)), '%s-%s-%s' % (name, provider, n))
            check.note('A Juno: %s of a B session' % name, got if isinstance(got, str) else json.dumps(got), provider, phase)


def main():
    pair.start()
    ids = {}
    for provider in providers:
        ids[provider] = b.launch(provider, 'question\nSAY answer-%s-kiwi' % provider); b.has(ids[provider], 'answer-%s-kiwi' % provider); b.settled(ids[provider])
    ja, jb = (rig.bus('lookout.open', {})['sessionId'] for rig in (a, b))
    for rig, juno in ((a, ja), (b, jb)): rig.settled(juno)
    round('running', ja, jb, ids)
    for id in ids.values(): b.end(id)
    b.kill(); a.kill(); b.start(); a.start(); pair.linked()
    a.settled(ja); b.settled(jb)
    round('stopped+both restarted', ja, jb, ids)


if __name__ == '__main__':
    try: main()
    finally: check.save(); pair.close()
