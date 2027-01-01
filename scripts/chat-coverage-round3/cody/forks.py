#!/usr/bin/env python3
"""A random tree of Codex forks that go back: to any message, also one from before the fork, several times, to
the first; the engine killed, sessions stopped and resumed in between. Every chat is compared with what was said
in it, the agent's memory with that too, and at the end all once more from an import.
   forks.py <stream|pty> <seed> [ops=25] [ids]"""
from cody_lib import *
t, seed, ops = sys.argv[1], int(sys.argv[2]), int((sys.argv[3:] or [25])[0]); ids = (sys.argv[4:] or ['unique'])[0]
R = random.Random(seed); r = CodyRig('forks-%s-%d-%s' % (t, seed, ids), ids); has, alive, names, n = {}, set(), {}, [0]; history = []


def shown(id):
    return [(k, re.sub(r'\D+', '', x.split()[0]) if k != 'notice' else x) for k, x in told(of_chat(r, id)) if k in 'UCA' or k in ('HTTP', 'error')]


def want(id): return [x for q in has[id] for x in (('U', str(q)), ('C', str(q)), ('A', str(q)))]


def look(id, when, wait=6):
    end = time.time() + wait
    while shown(id) != want(id) and time.time() < end: time.sleep(.3)
    got = shown(id)
    return check('%s %d %s: %s' % (t, seed, names[id], when), '' if got == want(id) else '      want %s\n      got  %s\n      after %s' % (has[id], ' '.join(k + x for k, x in got), history[-8:]))


def turn(id):
    n[0] += 1; q = n[0]; at = len(r.requests()); has[id].append(q)
    r.say(id, 'Q%d x\nTOOL echo m-%d\nSAY end-%d' % (q, q, q)); r.has(id, 'end-%d' % q, 40); r.settled(id, 20)
    last = [x for x in r.requests(at) if any('Q%d x' % q in y for _, y in x['turns'])]
    if not last: check('%s %d %s: turn %d reached the model' % (t, seed, names[id], q), '      it did not: %s' % r.chat(id)[-2:]); return
    memory = [int(m) for role, y in last[-1]['turns'] if role == 'user' for m in re.findall(r'Q(\d+) x', y)]
    if memory != has[id]: check('%s %d %s: what the agent remembers' % (t, seed, names[id]), '      want %s got %s' % (has[id], memory))


def mid(id, q): return next(i.get('uuid') or i.get('message_id') for i in r.items(id) if i['kind'] == 'user_message' and re.search(r'Q%d x' % q, i['text']))


def resume(id):
    if id in alive: return
    r.launch('codex', None, resume=id, transport=t); alive.add(id); r.settled(id, 20); time.sleep(1)


try:
    r.start(); n[0] = 1; id = r.launch('codex', 'Q1 x\nTOOL echo m-1\nSAY end-1', transport=t); has[id] = [1]; alive.add(id); names[id] = 's0'; r.has(id, 'end-1', 40); r.settled(id); time.sleep(.5)
    for _ in range(2): turn(id)
    look(id, 'three turns')
    for step in range(ops):
        id = R.choice(list(has)[-4:]); op = R.choice(['say', 'say', 'fork', 'forkat', 'back', 'back', 'back', 'kill', 'stop', 'killback'])
        if op in ('fork', 'forkat') and len(has) > 6: op = 'back'
        if op in ('back', 'killback', 'forkat') and not has[id]: op = 'say'
        if op == 'forkat' and len(has[id]) < 2: op = 'say'      # refused: nothing before it
        if op == 'stop' and id not in alive: op = 'say'
        history.append((op, names[id], list(has[id])))
        try:
            if op == 'say': resume(id); turn(id)
            if op in ('back', 'killback'):
                resume(id); q = R.choice(has[id]); history[-1] += (q,); r.bus('sessions.revert', {'sessionId': id, 'userMessageId': mid(id, q)}); has[id] = has[id][:has[id].index(q)]
                if op == 'killback': r.restart(); r.settled(id); look(id, 'killed right after going back to %d' % q)
                else: time.sleep(.7)
                if R.random() < .7: turn(id)
            if op in ('fork', 'forkat'):
                p = {'sessionId': id}; keep = list(has[id])
                if op == 'forkat': q = R.choice(has[id][1:]); history[-1] += (q,); p['atMessageId'] = mid(id, q); keep = keep[:keep.index(q)]
                f = r.bus('launch.fork', p)['sessionId']; has[f] = keep; names[f] = 's%d<%s' % (len(names), names[id].split('<')[0]); alive.add(f); r.settled(f, 20); time.sleep(1.5); look(id, 'the forked one is as before'); id = f
                if R.random() < .6: turn(id)
            if op == 'kill': r.restart(); [r.settled(x, 20) for x in alive]; time.sleep(1); [look(x, 'killed, up') for x in has]; continue
            if op == 'stop': r.end(id); alive.discard(id); time.sleep(.7)
        except (Refused, StopIteration) as e: check('%s %d %s: %s' % (t, seed, names[id], history[-1]), '      refused: %r' % str(e)[:300])
        look(id, op)
    r.restart(); [look(x, 'all, killed and up') for x in has]
    for x in list(alive): r.end(x); alive.discard(x)
    time.sleep(1); [look(x, 'all stopped') for x in has]
    r.anew(); [look(x, 'all imported') for x in has]
    for x in list(has)[:4]: resume(x); turn(x); look(x, 'resumed after that, a turn')
    print('%s: %d sessions, %d bad' % (sys.argv[1:], len(has), len(bad)))
finally: r.close()
