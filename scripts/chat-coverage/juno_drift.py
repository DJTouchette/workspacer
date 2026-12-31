#!/usr/bin/env python3
"""Whether a catch-up's cursor means the same place after an engine restart in
a chat with more than plain turns: approvals, an interrupted turn, a change of
model, reasoning.   juno_drift.py <provider>"""
from juno_common import *

provider = sys.argv[1]
rig = JunoRig('juno-drift-' + provider, config=config(summaryProvider='claude'))
check = Checks('drift-' + provider)


def seq(id): return rig.http('GET', '/sessions/%s/conversation?limit=1' % id)[1]['seq']


def kinds(id): return [i['kind'] + ('!' if i.get('notice') else '') for i in rig.items(id)]


def main():
    rig.start(); juno = Juno(rig); rig.settled(juno.id)
    id = rig.launch(provider, ask(1, 'THINK thought-1')); check('running', 'turn 1', lambda: rig.has(id, 'answer-1-kiwi')); rig.settled(id)
    def part(what, run):
        try: check.note('running', what, run())
        except Exception as e: check.note('running', what, 'refused: %s' % e)
    # An interrupted turn.
    rig.say(id, 'question-2-mango\nSLOW 20\nSAY answer-2-kiwi'); time.sleep(4); part('interrupt', lambda: rig.bus('sessions.signal', {'sessionId': id, 'signal': 'SIGINT'})); rig.settled(id, 30); time.sleep(1)
    model = {'claude': 'sonnet', 'codex': 'gpt-5.5', 'opencode': 'fake/fake-model', 'pi': 'fake/fake-model'}.get(provider, 'fake-model')
    part('change the model', lambda: rig.bus('sessions.setModel', {'sessionId': id, 'model': model}))
    part('compact', lambda: rig.bus('sessions.compact', {'sessionId': id}, timeout=60)); time.sleep(4); rig.settled(id)
    for n in (3, 4): rig.say(id, ask(n, 'THINK thought-%d' % n)); check('running', 'turn %d' % n, lambda: rig.has(id, 'answer-%d-kiwi' % n)); rig.settled(id); time.sleep(0.5)
    juno.catch_up(id); was, had = seq(id), kinds(id); time.sleep(3)
    rig.kill(); rig.start(); rig.settled(id); time.sleep(1)
    check('restarted', 'the same number of items and last seq', lambda: ((seq(id), kinds(id)) == (was, had), 'seq %s, was %s; %s; was %s' % (seq(id), was, kinds(id), had)))
    for n in range(5, 5 + int(os.environ.get('COV_TURNS', 1))): rig.say(id, ask(n)); rig.has(id, 'answer-%d-kiwi' % n); rig.settled(id); time.sleep(0.5)
    def after():
        since = len(rig.requests()); juno.catch_up(id); heading, got = new_requests(summaries(rig, since)[-1]); want = list(range(5, n + 1))
        return got == want, 'reads requests %s as %r, want %s' % (got, heading, want)
    check('restarted', 'catch-up reads only what is new', after)
    rig.end(id); time.sleep(3); was, had = seq(id), kinds(id); rig.kill(); rig.start(); time.sleep(1)
    check('stopped+up', 'the same number of items and last seq', lambda: ((seq(id), kinds(id)) == (was, had), 'seq %s, was %s; %s; was %s' % (seq(id), was, kinds(id), had)))
    def nothing():
        since = len(rig.requests()); juno.catch_up(id); p = summaries(rig, since)
        return not p, 'summary written again: %s' % (new_requests(p[-1]),) if p else ''
    check('stopped+up', 'catch-up has nothing to read', nothing)


if __name__ == '__main__':
    try: main()
    finally: check.done(rig.root + '/juno.json'); rig.close()
