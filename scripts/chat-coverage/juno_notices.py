#!/usr/bin/env python3
"""Whether Juno takes Workspacer's own notices for the agent's last words: the
thread ends with a message it never took, so the driver notes that in the chat.
Then a question to a thread that is at work.   juno_notices.py [provider ...]"""
from juno_common import *

rig = JunoRig('juno-notices', config=config(summaryProvider='claude'))
check = Checks('notices')


def main():
    rig.start(); juno = Juno(rig); rig.settled(juno.id)
    for provider in sys.argv[1:] or PROVIDERS:
        c = lambda phase, what, run: check(phase, provider + ': ' + what, run)
        id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi', 90); rig.settled(id); time.sleep(0.5)
        rig.say(id, 'question-2-mango\nSLOW 25\nSAY answer-2-kiwi'); until(lambda: rig.row(id).get('mode') not in ('input', 'idle'), 15); time.sleep(3)
        def busy():
            since = len(rig.requests()); r = juno.ask(id, 'Why at-work?'); given = [whole(q) for q in rig.requests(since) if 'at-work' in whole(q)]
            return bool(given) and 'question-2-mango' in given[0] and 'answer-1-kiwi' in given[0] and r['working'], 'source=%s working=%s has turn 2: %s, says it still works: %s' % (r['source'], r['working'], bool(given) and 'question-2-mango' in given[0], bool(given) and 'still working' in given[0])
        c('at work', 'a question to the thread', busy)
        try: rig.say(id, 'question-3-mango\nSAY answer-3-kiwi')
        except Exception as e: check.note('at work', provider + ': a message while it works', e)
        time.sleep(1); rig.end(id); time.sleep(1.5)
        items = rig.items(id); notices = [i['text'] for i in items if i['kind'] == 'assistant_text' and i.get('notice')]
        check.note('stopped', provider + ': the end of its chat', [(i['kind'], i.get('notice'), str(i.get('text'))[:120]) for i in items[-5:]])
        if not notices: check.note('stopped', provider, 'no notice in this chat: nothing to test'); continue
        def last_words():
            since = len(rig.requests()); juno.catch_up(id); p = summaries(rig, since)
            final = p[-1][p[-1].rfind('Final message:'):][:300] if p else ''
            return bool(p) and not any(n[:60] in final for n in notices), 'the summary model is given: %r' % final
        c('stopped', 'catch-up: a notice is not its final message', last_words)
        def read():
            since = len(rig.requests()); juno.ask(id, 'Why stopped-now?'); p = [whole(q) for q in rig.requests(since) if 'stopped-now' in whole(q)][0]
            return not any('Agent:\n' + n[:60] in p for n in notices), 'the reader is given: %r' % p[p.find(notices[-1][:40]) - 60:][:200]
        c('stopped', 'question: a notice is not the agent speaking', read)
        c('stopped', 'get_conversation lastMessage', lambda: (not any(n[:60] in rig.mcp_call('get_conversation', {'sessionId': id, 'lastMessage': True})[1] for n in notices), rig.mcp_call('get_conversation', {'sessionId': id, 'lastMessage': True})[1][:300]))


if __name__ == '__main__':
    try: main()
    finally: check.done(rig.root + '/juno.json'); rig.close()
