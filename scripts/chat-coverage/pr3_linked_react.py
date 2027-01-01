#!/usr/bin/env python3
"""Reactions over a link, on the chat of the other machine's Juno: set there
(from here they are refused), seen from here after that machine restarted and with its provider's files gone; and
her own reset recap without those files.   pr3_linked_react.py claude|codex"""
from linked_lib import *
import shutil

provider = (sys.argv[1:] or ['claude'])[0]
pair = Pair('react-' + provider); a, b = pair.a, pair.b
check = Checks('react-' + provider)


def main():
    pair.start()
    jb = b.bus('lookout.open', {'provider': provider}, timeout=200)['sessionId']; b.settled(jb)
    check.note('B Juno runs on', b.row(jb).get('provider'), provider, 'running')
    for n in (1, 2): b.say(jb, 'question-%d-mango\nSAY answer-%d-kiwi' % (n, n)); b.has(jb, 'answer-%d-kiwi' % n); b.settled(jb)
    far = lambda: a.bus('hub:b/sessions.conversation', {'sessionId': jb})
    def mid(n): return next(i['message_id'] for i in far()['items'] if i['kind'] == 'assistant_text' and 'answer-%d-kiwi' % n in i['text'])
    def seen(want):
        r = far(); by = {i.get('message_id'): i.get('text', '') for i in r['items']}; got = [(x['emoji'], next((w for w in ('answer-1-kiwi', 'answer-2-kiwi') if w in by.get(x['message_id'], '')), None)) for x in (r.get('reactions') or {}).get('items', [])]
        return sorted(got) == sorted(want), got
    def react(n, emoji): return lambda: (lambda r: (bool(r.get('ok')), r))(b.bus('sessions.react', {'sessionId': jb, 'messageId': mid(n), 'emoji': emoji}))
    want = [('👍', 'answer-1-kiwi')]
    check('the user reacts', react(1, '👍'), provider, 'running'); check('A sees it on that message', lambda: seen(want), provider, 'running'); time.sleep(2)
    b.kill(); b.start(); pair.linked(); b.settled(jb)
    check('A sees it on that message', lambda: (until(lambda: seen(want)[0], 30), seen(want)[1]), provider, 'B restarted')
    want.append(('🎉', 'answer-2-kiwi')); check('the user reacts', react(2, '🎉'), provider, 'B restarted'); time.sleep(2)
    b.kill()
    for o in ('.claude/projects', '.codex/sessions'): shutil.rmtree(b.home + '/' + o, ignore_errors=True)
    b.start(); pair.linked(); b.settled(jb)
    check('A sees both', lambda: (until(lambda: seen(want)[0], 30), seen(want)[1]), provider, 'B files gone')
    def reset():
        since = len(b.requests()); o = b.bus('lookout.open', {'fresh': True}, timeout=200)
        full = lambda q: '\n'.join(t for _, t in q['turns'])
        got = until(lambda: [full(q) for q in b.requests(since) if 'about to be reset' in full(q)], 60)
        return bool(got) and 'answer-1-kiwi' in got[0] and 'question-2-mango' in got[0], (o, (got or [''])[0][-500:])
    check('her reset recap reads the whole chat', reset, provider, 'B files gone')


if __name__ == '__main__':
    try: main()
    finally: check.save(); pair.close()
