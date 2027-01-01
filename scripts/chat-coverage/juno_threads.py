#!/usr/bin/env python3
"""What Juno reads of one user's thread: a question to it, the running summary
and the catch-up of its lineage (cursor over engine restarts), the fleet
picture, and picking it up again. The thread runs, is stopped, and both after
the engine was killed.   juno_threads.py <provider> [summary provider]"""
from juno_common import *

provider = sys.argv[1]
writer = sys.argv[2] if len(sys.argv) > 2 else None
name = provider + ('-by-' + writer if writer else '')
rig = JunoRig('juno-threads-' + name, config=config(**({'summaryProvider': writer} if writer else {})))
check = Checks(name)
turns = 0
# A turn over in a tenth of a second is not seen as one (COV_SLOW=0 shows it).
SLOW = ['SLOW ' + os.environ.get('COV_SLOW', '2')]


def turn(id, *more, send=None):
    global turns
    turns += 1; text = ask(turns, *SLOW, *more); n = turns
    (send or (lambda t: rig.say(id, t)))(text)
    ok = rig.has(id, 'answer-%d-kiwi' % n, 90); rig.settled(id); time.sleep(0.5)
    return ok, rig.chat(id)[-6:]


def questioned(phase, id):
    """The answering model must be given every question, answer and tool call."""
    def run():
        since = len(rig.requests()); word = 'asked-%s-%d' % (phase.replace(' ', '-'), since)
        reply = juno.ask(id, 'Why %s?' % word)
        given = [r for r in rig.requests(since) if word in whole(r)]
        if not given: return False, 'no model got the question: %s' % reply
        text = whole(given[0])
        fork = provider == 'claude' and phase in ('running', 'restarted')
        # A fork has what tools printed; the reader only gets the calls.
        lost = [w for n in range(1, turns + 1) for w in ('question-%d-mango' % n, 'answer-%d-kiwi' % n, *(['ran-%d' % (1000 + n)] if fork else [])) if w not in text]
        if not fork and text.count('- [tool] ') < turns: lost.append('%d tool calls of %d' % (text.count('- [tool] '), turns))
        info = 'source=%s transcript=%s path=%s tools=%d' % (reply['source'], reply.get('transcript'), given[0]['path'], len(given[0]['tools']))
        return not lost and (reply['source'] == 'fork') == fork, info + (' LOST %s in %s' % (lost, text[-800:]) if lost else '')
    check(phase, 'a question to the thread', run)


def caught_up(phase, id, new, by_juno=False):
    """`new`: the numbers of the turns this catch-up must read; none twice, none
    left out. `by_juno`: she sent them, so they are not the user's requests."""
    def run():
        since = len(rig.requests()); reply = juno.catch_up(id); prompts = summaries(rig, since)
        info = 'cached=%s members=%s prompts=%d' % (reply.get('cached'), reply.get('members'), len(prompts))
        if not new: return not prompts and bool(reply.get('summary')), info + ' ' + str(reply)[:300]
        if not prompts: return False, info + ' no summary was written for %s: %s' % (new, reply)
        heading, got = new_requests(prompts[-1])
        return got == ([] if by_juno else new) and newest_reply(prompts[-1])[-1:] == [str(new[-1])], '%s; requests %r %s, last reply %s, want %s' % (info, heading, got, newest_reply(prompts[-1]), new)
    return check(phase, 'catch-up reads turns %s' % new, run)


def pictured(phase, id, state):
    def run():
        b = juno.briefing(); entry = next((f for f in b['fleet'] if f['rootId'] == id), None)
        if not entry: return False, 'not in the fleet: %s' % b['fleet']
        return entry.get('state') == state, 'fleet entry %s; events %s' % ({k: entry.get(k) for k in ('state', 'ended', 'label', 'provider')}, [e['kind'] for e in b['events'] if e.get('sessionId') == id or e.get('rootId') == id])
    check(phase, 'the fleet picture', run)


def picked_up(phase, id):
    """resume_session: goes on in the same chat, and the agent still knows it."""
    def run():
        since = len(rig.requests()); before = len(rig.chat(id))
        ok, tail = turn(id, send=lambda t: juno.call('resume', sessionId=id, message=t))
        if not ok: return False, 'no answer: %s' % tail
        text = json.dumps(rig.chat(id)); n = turns
        twice = [i for i in range(1, n + 1) if text.count('question-%d-mango' % i) != 1]
        mine = [whole(r) for r in rig.requests(since) if 'question-%d-mango' % n in whole(r)]
        knows = provider == 'antigravity' or any('answer-1-kiwi' in m for m in mine)  # the stand-in asks no model
        return not twice and knows, 'chat %d to %d items; questions not there once: %s; the agent %s its earlier turns' % (before, len(rig.chat(id)), twice, 'has' if knows else 'LOST')
    global turns
    was = turns
    if check(phase, 'resume_session of a stopped thread', run): return True
    turns = was
    def plainly():
        since = len(rig.requests()); ok, tail = turn(id, send=lambda t: rig.launch(provider, t, resume=id))
        mine = [whole(r) for r in rig.requests(since) if 'question-%d-mango' % turns in whole(r)]
        return ok and any('answer-1-kiwi' in m for m in mine) and all(json.dumps(rig.chat(id)).count('question-%d-mango' % i) == 1 for i in range(1, turns + 1)), '' if ok else tail
    if not check(phase, 'an ordinary resume (launch) does go on', plainly): turns = was
    rig.end(id); time.sleep(1)
    juno.catch_up(id); return False


def main():
    global juno, turns
    rig.start(); juno = Juno(rig); rig.settled(juno.id)
    turns = 1; id = rig.launch(provider, ask(1, *SLOW))
    check('running', 'turn 1', lambda: (rig.has(id, 'answer-1-kiwi', 90), rig.chat(id))); rig.settled(id)
    check('running', 'turn 2', lambda: (turn(id)[0], ''))
    check('running', 'turn 3', lambda: (turn(id)[0], ''))
    third = time.time()
    questioned('running', id); pictured('running', id, 'idle')
    check.note('running', 'seq', {k: rig.http('GET', '/sessions/%s/conversation' % id)[1].get(k) for k in ('seq', 'first_seq', 'epoch')})
    def running_summary():
        # Due after three turns of the root, 90 s after the last.
        got = until(lambda: juno.briefing()['summaries'].get(id), 150 - (time.time() - third), 2)
        prompts = summaries(rig); heading, seen = new_requests(prompts[-1]) if prompts else (None, None)
        return bool(got) and seen == [1, 2, 3], 'summary %s; %d prompts; requests %r %s; after %d s' % (str(got)[:200], len(prompts), heading, seen, time.time() - third)
    if check('running', 'the running summary after three turns', running_summary): caught_up('running', id, [])
    else: caught_up('running', id, [1, 2, 3])
    check('running', 'turn 4', lambda: (turn(id)[0], '')); caught_up('running', id, [4]); caught_up('running', id, [])
    time.sleep(3)  # Juno's events file is written 1.5 s after a change
    rig.kill(); rig.start(); rig.settled(id); time.sleep(1)
    check.note('restarted', 'seq', {k: rig.http('GET', '/sessions/%s/conversation' % id)[1].get(k) for k in ('seq', 'first_seq', 'epoch')})
    pictured('restarted', id, 'idle'); caught_up('restarted', id, []); questioned('restarted', id)
    check('restarted', 'turn 5', lambda: turn(id)); caught_up('restarted', id, [5]); caught_up('restarted', id, [])
    check('stopped', 'stops', lambda: (rig.end(id), rig.row(id).get('mode'))); time.sleep(1)
    pictured('stopped', id, 'idle'); questioned('stopped', id); caught_up('stopped', id, [])
    if picked_up('stopped', id): caught_up('stopped', id, [6], True); rig.end(id)
    time.sleep(3)
    rig.kill(); rig.start(); time.sleep(1)
    pictured('stopped+up', id, 'idle'); questioned('stopped+up', id); caught_up('stopped+up', id, [])
    if picked_up('stopped+up', id): caught_up('stopped+up', id, [turns], True)


if __name__ == '__main__':
    try: main()
    finally: check.done(rig.root + '/juno.json'); rig.close()
