#!/usr/bin/env python3
"""Hand-off: the three briefs of a chat, the transcript beside them, and that
the next agent gets them, per provider and phase.   handoff_brief.py <provider>"""
import sys
from handoff_rig import *

provider = sys.argv[1]
rig = Rig('handoff-brief-' + provider); rig.who = provider
A, B, C = (rig.project + '/' + n for n in ('made-file.txt', 'read-file.txt', 'late-file.txt'))
LONG = 'long-start ' + 'word ' * 700 + 'long-end'


def turn1(): return 'ask-one-mango%s\n%s\n%s\nTOOL echo out-of-tool-one\nSAY said-one-kiwi %s' % ('\nKEYS' if provider == 'antigravity' else '', reads_file(provider, B), edits(provider, A), LONG)
def turn2(): return 'ask-two-mango\nTOOL echo out-of-tool-two\nSAY said-two-kiwi'


def look(id, turns, author):
    said = ['ask-one-mango', 'said-one-kiwi', 'ask-two-mango', 'said-two-kiwi'][:2 * turns] + (['ask-three-mango', 'said-three-kiwi'] if turns > 2 else [])
    c = rig.check
    reply, brief, whole = rig.brief(id)
    c('brief ok, both files', lambda: (reply.get('ok') and bool(brief) and bool(whole), reply))
    c('brief: requests and answers in order', lambda: in_order(brief[brief.find('## Recent'):], *said))
    c('transcript: complete, in order', lambda: in_order(whole, *said))
    c('transcript: long answer uncut', lambda: ('long-end' in whole and '[truncated]' not in whole, whole[-300:]))
    c('transcript: nothing twice', lambda: ({w: whole.count('**User:**\n' + w) for w in said if 'ask' in w} == {w: 1 for w in said if 'ask' in w}, [l for l in whole.splitlines() if 'ask-' in l]))
    c('transcript: tool calls', lambda: (sum(l.startswith('- [tool]') for l in whole.splitlines()) >= 4, [l for l in whole.splitlines() if l.startswith('- [')]))
    c('transcript: says who', lambda: holds(whole, id, provider if provider != 'mine' else 'acp'))
    made = brief[brief.find('## Files modified'):].split('\n## ')[0:2] if '## Files modified' in brief else ''
    c('brief: file made is under Files modified', lambda: ('made-file.txt' in str(made[:2]) and 'read-file.txt' not in str(made[:1]), [l for l in brief.splitlines() if '##' in l or 'file' in l.lower() and l.startswith('- ')]))
    if provider != 'codex': c('brief: file read is named', lambda: holds(brief[brief.find('## Files'):].split('## Recent')[0], 'read-file.txt'))
    c('brief: no error line', lambda: ('Error' not in whole, [l for l in whole.splitlines() if 'Error' in l]))
    c('brief: tool calls made', lambda: (int(re_(r'Tool calls made: (\d+)', brief) or -1) >= 4, re_(r'(.*Tool calls made.*)', brief)))
    if author:
        n = len(rig.requests()); asked = time.time()
        r, text, _ = rig.brief(id, 'launch.handoffAgentBrief')
        rig.tell('agent brief', dict(r, took=round(time.time() - asked)))
        c('agent brief', lambda: (r.get('ok') and bool(text), r))
        if author == 'running': c('agent brief: written by the agent', lambda: (not r.get('fallback') and 'agent-wrote-this' in text, r))
        else: c('agent brief: falls back to the mechanical one', lambda: (r.get('fallback') is True and 'ask-one-mango' in text, r))
        rig.settled(id)
    n = len(rig.requests())
    r, text, _ = rig.brief(id, 'launch.handoffSummaryBrief')
    c('summary brief ok', lambda: (r.get('ok') and bool(text), r))
    c('summary: the model read the chat', lambda: (rig.heard(n, 'ask-one-mango', said[-1]), [r_['turns'][-1:] for r_ in rig.requests(n)]))
    c('summary: written by the model', lambda: (not r.get('fallback') and 'model-wrote-this' in text, r))


def re_(pattern, text):
    import re
    m = re.search(pattern, text); return m and m.group(1)


def successor(id, to):
    """A provider switch: the next agent reads both files, as told."""
    reply = rig.bus('launch.handoffBrief', {'sessionId': id}); path = reply['path']; n = len(rig.requests())
    text = takeover(path) + '\nTOOL cat %s\nTOOL cat %s\nSAY took-over-kiwi' % (path, path[:-3] + '-transcript.md')
    next = rig.launch(to, text, continuesFrom=id)
    rig.check('successor %s answers' % to, lambda: (rig.has(next, 'took-over-kiwi'), rig.chat(next)))
    rig.check('successor %s: its model got the takeover' % to, lambda: rig.heard(n, LEAD, path))
    rig.check('successor %s: and could read both files' % to, lambda: rig.heard(n, 'ask-one-mango', 'said-two-kiwi', '# Session handoff brief', '# Conversation transcript'))
    return next


def main():
    open(B, 'w').write('read me\n')
    rig.start(); rig.phase = 'running'
    id = rig.launch(provider, turn1())
    rig.check('turn one', lambda: (rig.has(id, 'said-one-kiwi'), rig.chat(id)))
    rig.settled(id); rig.say(id, turn2())
    rig.check('turn two', lambda: (rig.has(id, 'said-two-kiwi'), rig.chat(id)))
    rig.settled(id)
    rig.tell('tools', [(i['name'], str(i['input'])[:120]) for i in rig.items(id) if i['kind'] == 'tool_use'])
    look(id, 2, False)
    rig.restart(); rig.settled(id); rig.phase = 'killed+up'; look(id, 2, 'running')
    rig.end(id); time.sleep(1); rig.phase = 'stopped'; look(id, 2, False)
    rig.restart(); rig.phase = 'stopped+up'; look(id, 2, 'stopped')
    rig.lose(provider); rig.restart(); rig.phase = 'files gone'; look(id, 2, False)
    if '-s' in sys.argv: successor(id, 'claude' if provider != 'claude' else 'codex')


if __name__ == '__main__':
    try: main()
    finally: rig.close()
