#!/usr/bin/env python3
"""A catch-up of a root with workers on other providers, the workers stopped
and the engine killed, and Juno moved to another provider. No Pi or OpenCode: the hub starts neither,
so neither can be a worker."""
from juno_common import *

rig = JunoRig('juno-lineage', config=config(summaryProvider='claude'))
check = Checks('lineage')


def main():
    rig.start(); juno = Juno(rig); rig.settled(juno.id)
    root = rig.launch('claude', ask(1)); rig.has(root, 'answer-1-kiwi'); rig.settled(root)
    workers = {}
    for n, p in enumerate(('codex', 'copilot', 'antigravity'), 11):
        workers[p] = rig.launch(p, ask(n), parentSessionId=root); rig.has(workers[p], 'answer-%d-kiwi' % n, 90); rig.settled(workers[p])
    time.sleep(2)
    def lineage(want, n):
        since = len(rig.requests()); r = juno.catch_up(root); p = summaries(rig, since)
        if not p: return False, 'no summary written: %s' % r
        got = sorted(set(re.findall(r'answer-(\d+)-kiwi', ''.join(re.findall(r'Final message:\n<<<\n(.*?)\n>>>', p[-1], re.S)))), key=int)
        return got == want and len(r['members']) == n, 'last messages %s of %d members, want %s' % (got, len(r['members']), want)
    check('running', 'catch-up has each worker\'s last words', lambda: lineage(['11', '12', '13'], 4))  # the root's last words are on the last worker's end
    for n, (p, id) in enumerate(workers.items(), 21): rig.say(id, ask(n)); rig.has(id, 'answer-%d-kiwi' % n, 120); rig.settled(id); time.sleep(1); rig.end(id)
    rig.say(root, ask(2)); rig.has(root, 'answer-2-kiwi'); rig.settled(root); rig.end(root); time.sleep(3)
    rig.kill(); rig.start(); time.sleep(1)
    check('stopped+up', 'catch-up has what each said since', lambda: lineage(['2', '21', '22', '23'], 4))
    entry = lambda: next((f for f in juno.briefing()['fleet'] if f['rootId'] == root), {})
    check('stopped+up', 'the fleet picture has one lineage of four', lambda: (entry().get('members') == 4 and entry().get('ended') is True, entry()))
    # Juno on another provider: what the hub kept goes with her, not her old chat.
    rig.say(juno.id, 'question-1-mango\nSAY answer-1-kiwi'); rig.has(juno.id, 'answer-1-kiwi'); rig.settled(juno.id); old = juno.id
    juno.open(provider='codex'); rig.settled(juno.id)
    until(lambda: any('about to be reset' in whole(r) for r in rig.requests()), 40); time.sleep(3)
    since = len(rig.requests()); rig.say(juno.id, 'question-2-mango\nSAY answer-2-kiwi'); rig.has(juno.id, 'answer-2-kiwi')
    mine = [whole(r) for r in rig.requests(since) if 'question-2-mango' in whole(r)]
    check('another provider', 'her recap goes along, her old chat stays', lambda: (juno.id != old and bool(mine) and 'wrap-up-recap' in mine[0] and 'answer-1-kiwi' in str(rig.chat(old)), juno.opened))


if __name__ == '__main__':
    try: main()
    finally: check.done(rig.root + '/juno.json'); rig.close()
