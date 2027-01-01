#!/usr/bin/env python3
"""Whether the place a catch-up read up to survives the engine: replies of
several words, a restart, then `few` turns (nothing twice), another restart,
then as many turns as it takes for the chat's sequence to pass that place
(nothing left out).   juno_cursor.py <provider>"""
from juno_common import *

provider = sys.argv[1]
rig = JunoRig('juno-cursor-' + provider, config=config(summaryProvider='claude'))
check = Checks('cursor-' + provider)
turns = 0


def seq(id): return rig.http('GET', '/sessions/%s/conversation?limit=1' % id)[1]['seq']


def turn(id):
    global turns
    ends = lambda: sum(e['kind'] == 'finished' and e.get('sessionId') == id for e in juno.briefing()['events'])
    turns += 1; before = ends(); rig.say(id, 'question-%d-mango\nSLOW 1\n%s' % (turns, long_reply(turns)))
    # OpenCode without a network stalls a turn for 100 s once (it installs a package).
    if not until(lambda: ends() > before, 150): raise RuntimeError('turn %d did not end' % turns)
    time.sleep(0.5)


def catch_up(phase, id, want):
    def run():
        since = len(rig.requests()); reply = juno.catch_up(id); p = summaries(rig, since)
        if not p: return False, 'no summary was written: %s' % reply
        heading, got = new_requests(p[-1]); gap = re.findall(r'\(About \d+ earlier conversation entries were not read.\)', p[-1])
        return got == want, 'reads requests %s (%r), new are %s; %s' % (got, heading, want, gap or 'and says nothing of a gap')
    check(phase, 'catch-up of turns %s' % want, run)


def restart(id): time.sleep(115 if provider == "opencode" and turns == 2 else 3); rig.kill(); rig.start(); rig.settled(id); time.sleep(1)


def main():
    global juno, turns
    rig.start(); juno = Juno(rig); rig.settled(juno.id)
    turns = 1; id = rig.launch(provider, 'question-1-mango\nSLOW 1\n' + long_reply(1)); rig.has(id, 'word-29', 90); rig.settled(id); time.sleep(1)
    turn(id); juno.catch_up(id); at = seq(id); restart(id)
    check('restarted', 'the sequence goes on', lambda: (seq(id) == at, 'last seq %d, before the restart %d' % (seq(id), at)))
    turn(id); catch_up('restarted', id, [3])
    turn(id); turn(id); catch_up('restarted', id, [4, 5]); at = seq(id); restart(id); now = seq(id)
    check.note('restarted twice', 'last seq', '%d, before the restart %d' % (now, at)); first = turns + 1
    while (turns < first + 1 or seq(id) <= at) and turns < 14: turn(id)
    check.note('restarted twice', 'turns until the sequence passed it', '%d, now %d' % (turns - first + 1, seq(id)))
    catch_up('restarted twice', id, list(range(first, turns + 1)))


if __name__ == '__main__':
    try: main()
    finally: check.done(rig.root + '/juno.json'); rig.close()
