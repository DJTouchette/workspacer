#!/usr/bin/env python3
"""Claude after /clear: what its chat shows, and which conversation the agent
really goes on with when it is picked up, resumed, forked or asked.   pr3_clear.py"""
from juno_common import *

rig = JunoRig('pr3-clear', config=config(summaryProvider='claude'))
check = Checks('clear')


def turn(id, n, send=None):
    """Turn n; which earlier questions reached the model with it."""
    since = len(rig.requests()); text = 'question-%d-mango\nSLOW 1\nSAY answer-%d-kiwi' % (n, n)
    (send or (lambda t: rig.say(id, t)))(text)
    until(lambda: any('question-%d-mango' % n in whole(r) for r in rig.requests(since)), 40); rig.settled(id); time.sleep(1.5)
    got = [whole(r) for r in rig.requests(since) if 'question-%d-mango' % n in whole(r)]
    return [int(x) for x in re.findall(r'question-(\d+)-mango', got[0])] if got else None


def shows(phase, id, ns):
    check(phase, 'the chat shows turns %s once' % ns, lambda: ([int(n) for k, t in rig.chat(id) if k == 'user_message' for n in re.findall(r'question-(\d+)-mango', str(t))] == ns, rig.chat(id)))


def main():
    rig.start(); juno = Juno(rig)
    for how in ({}, {'transport': 'pty'}):
        t = how.get('transport', 'stream'); id = rig.launch('claude', 'question-1-mango\nSAY answer-1-kiwi', **how); rig.has(id, 'answer-1-kiwi', 90); rig.settled(id); time.sleep(1)
        check.note(t, 'turn 2 reached the model with', turn(id, 2)); rig.say(id, '/clear'); time.sleep(4); rig.settled(id)
        check(t + ' cleared', 'the agent has turns [3]', lambda: (lambda g: (g == [3], g))(turn(id, 3))); shows(t + ' cleared', id, [1, 2, 3])
        rig.kill(); rig.start(); rig.settled(id); time.sleep(1); shows(t + ' restarted', id, [1, 2, 3])
        check(t + ' restarted', 'the agent has turns [3, 4]', lambda: (lambda g: (g == [3, 4], g))(turn(id, 4)))
        def forked():
            new = rig.bus('launch.fork', {'sessionId': id}); new = new.get('sessionId'); rig.settled(new); time.sleep(2); g = turn(new, 9); shows(t + ' fork', new, [1, 2, 3, 4, 9]); rig.end(new)
            return g == [3, 4, 9], 'the fork\'s agent has %s' % g
        check(t + ' fork', 'the fork goes on with [3, 4]', forked)
        rig.end(id); time.sleep(1)
        check(t + ' resumed', 'the agent has turns [3, 4, 5]', lambda: (lambda g: (g == [3, 4, 5], g))(turn(id, 5, lambda x: rig.launch('claude', x, resume=id, **how))))
        shows(t + ' resumed', id, [1, 2, 3, 4, 5]); rig.end(id)


if __name__ == '__main__':
    try: main()
    finally: check.done(rig.root + '/juno.json'); rig.close()
