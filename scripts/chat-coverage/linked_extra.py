#!/usr/bin/env python3
"""What is left of linked machines: the app's polling cursor across a restart
of B, subagent chats, what a move loses of a long chat, a machine that is away
after a move, and a link that may only look.   linked_extra.py [provider ...]"""
from linked_lib import *

providers = sys.argv[1:] or ['claude', 'codex', 'copilot', 'antigravity', 'pi']
MOVES = ('claude', 'codex', 'copilot', 'antigravity')
SUB = {'claude': ('Agent', {'description': 'look', 'prompt': 'SAY child-said', 'subagent_type': 'general-purpose', 'run_in_background': False}), 'codex': ('own@spawn_agent', {'message': 'SAY child-said'})}
pair = Pair('extra-' + providers[0]); a, b = pair.a, pair.b
check = Checks('extra-' + '-'.join(providers))
def far(method, **p): return a.bus('hub:b/' + method, p)


def polled(provider, id):
    """A client of A that holds a cursor, as the app does, while B's engine dies."""
    held = far('sessions.conversation', sessionId=id); cursor, epoch = held['seq'], held.get('epoch')
    b.kill(); b.start(); pair.linked(); b.settled(id)
    now = far('sessions.conversation', sessionId=id, sinceSeq=cursor, limit=200)
    whole_ = far('sessions.conversation', sessionId=id)
    check.note('cursor over B restart', {'seq before': cursor, 'after': whole_['seq'], 'epoch same': epoch == whole_.get('epoch'), 'items since cursor': len(now['items']), 'same item ids': held.get('item_ids') == whole_.get('item_ids')}, provider, 'B restarted')
    far('sessions.sendMessage', sessionId=id, text='late-question\nSAY late-answer')
    b.has(id, 'late-answer'); b.settled(id)
    later = far('sessions.conversation', sessionId=id, sinceSeq=cursor, limit=200)
    texts = [i.get('text') for i in later['items']]
    check('a poll from the old cursor gets just what is new', lambda: (texts[-1:] == ['late-answer'] and any('late-question' in str(t) for t in texts) and not any('question-1' in str(t) for t in texts), texts), provider, 'B restarted')


def main():
    pair.start(); pair.known()
    for provider in providers:
        long = 'early-marker ' + 'x' * 400 + ' END-OF-LONG-REQUEST\nSAY ' + 'y' * 6000 + ' answer-1-kiwi'
        id = b.launch(provider, long, **({'permissionMode': 'bypassPermissions'} if provider == 'antigravity' else {})); b.has(id, 'answer-1-kiwi'); b.settled(id)
        for n in (2, 3, 4):   # enough that the first request is out of the brief's recent part
            far('sessions.sendMessage', sessionId=id, text='question-%d-mango\nSAY %s answer-%d-kiwi' % (n, 'z' * 4000, n)); b.has(id, 'answer-%d-kiwi' % n); b.settled(id)
        polled(provider, id)
        if provider in SUB:
            tool, args = SUB[provider]
            far('sessions.sendMessage', sessionId=id, text='CALL %s %s\nSAY sub-done' % (tool, json.dumps(args))); b.has(id, 'sub-done', 90); b.settled(id); time.sleep(2)
            def child(): 
                subs = far('sessions.snapshot', sessionId=id).get('subagents') or []
                if not subs: return False, 'no subagents on the row'
                return holds(far('sessions.subagentConversation', sessionId=id, agentId=subs[0]['id']), 'child-said')
            check('subagent chat from A', child, provider, 'running')
            b.kill(); b.start(); pair.linked(); b.settled(id)
            check('subagent chat from A', child, provider, 'B restarted')
        if provider not in MOVES: continue
        move = a.bus('sessions.move', {'sessionId': id, 'from': 'b', 'brief': 'digest', 'project': a.project, 'fullAccess': True})['moveId']
        row = lambda: next(m for m in a.bus('sessions.moves')['moves'] if m['moveId'] == move)
        until(lambda: row()['state'] in ('done', 'stopped', 'cancelled'), 90); new = row()['newSessionId']
        until(lambda: any(i['kind'] == 'assistant_text' for i in a.items(new)), 60); a.settled(new)
        text = a.items(new)[0]['text']
        check('the whole first request came along', lambda: ('END-OF-LONG-REQUEST' in text, 'cut to: ' + text[text.find('early-marker'):][:280]), provider, 'moved')
        check('A shows or finds the part before the move', lambda: holds(unasked(a.bus('sessions.search', {'query': 'END-OF-LONG-REQUEST'})), new), provider, 'moved')
        b.kill()
        for name, run in (('conversation of the original', lambda: far('sessions.conversation', sessionId=id)), ('A alone knows the original', lambda: a.bus('sessions.conversation', {'sessionId': id}))):
            try: r = json.dumps(run())[:300]
            except Exception as e: r = str(e)
            check.note('B away after the move: ' + name, r, provider, 'moved, B down')
        b.start(); pair.linked()
        check('original still whole on B', lambda: holds(far('sessions.conversation', sessionId=id), 'END-OF-LONG-REQUEST', 'answer-4-kiwi', 'late-answer'), provider, 'moved')

    # A credential that may only look.
    p = b.cli('token', 'create', '--scope', 'view', '--json'); token = json.loads(p.stdout)['token'] if p.stdout.strip().startswith('{') else p.stdout.split()[0]
    with open(a.config + '/peer-v.token', 'w') as f: f.write(token)
    os.chmod(a.config + '/peer-v.token', 0o600)
    a.bus('federation.addPeer', {'name': 'v', 'url': 'ws://127.0.0.1:%d' % b.port, 'tokenFile': 'peer-v.token', 'dispatch': False})
    until(lambda: all(x['connected'] for x in a.bus('federation.peers')), 30)
    for method, p in (('sessions.conversation', {'sessionId': id}), ('sessions.find', {'sessionId': id, 'query': 'kiwi'}), ('sessions.search', {'query': 'kiwi'}), ('sessions.history', {}), ('sessions.transcript', {'sessionId': id}), ('sessions.sendMessage', {'sessionId': id, 'text': 'SAY no'}), ('launch.handoffBrief', {'sessionId': id})):
        try: r = 'answered ' + json.dumps(a.bus('hub:v/' + method, p))[:120]
        except Exception as e: r = str(e)
        check.note('view-only link: ' + method, r, '', 'running')


if __name__ == '__main__':
    try: main()
    finally: check.save(); pair.close()
