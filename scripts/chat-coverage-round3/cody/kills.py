#!/usr/bin/env python3
"""Random turns (calls both sides know, calls only the rollout has, thoughts, words between, side by side),
the engine killed at random points in them, messages steered in; the chat against the rollout after each
turn, after a stop, after a start, and imported anew.
   kills.py <stream|pty> <seed> [turns=5] [ids unique|same|turn] [opts: dead long steer nofo esc]"""
from cody_lib import *
t, seed = sys.argv[1], int(sys.argv[2]); turns = int((sys.argv[3:] or [5])[0]); ids = (sys.argv[4:] or ['unique'])[0]; opts = sys.argv[5:]
R = random.Random(seed); r = CodyRig('kills-%s-%s-%d%s' % (t, ids, seed, ''.join(opts)), ids); n = [0]; log = []


def name(only=False):
    n[0] += 1; return 'm-%s%d' % ('fo-' if only else '', n[0])


def turn(q):
    lines, took = ['Q%d what' % q], 0.0
    def wait(a, b):
        nonlocal took
        w = round(R.uniform(a, b), 2); took += w; lines.append('WAIT %s' % w)
    for _ in range(R.randint(2, 7)):
        k = R.choice(['tool', 'tool', 'pair', 'image', 'bad', 'esc', 'say', 'think'])
        if 'nofo' in opts and k in ('image', 'bad', 'esc'): k = 'tool'
        if k == 'esc' and 'esc' not in opts: k = 'image'
        if ids == 'same' and k == 'pair': k = 'tool'      # two of one id in one answer: Codex itself mixes those up
        if R.random() < .6: wait(.1, .5)
        if k == 'tool': lines.append('TOOL echo %s' % name())
        if k == 'pair': p = name(); lines += ['TOOL echo %s-a' % p, '+TOOL echo %s-b' % p]
        if k == 'image': lines.append('CALL view_image {"path": "/%s.png"}' % name(True))
        if k == 'bad': lines.append('CALL exec_command {"cmd": 7, "x": "%s"}' % name(True))
        if k == 'esc': lines.append('CALL exec_command {"cmd": "touch /root/%s", "sandbox_permissions": "require_escalated", "justification": "j"}' % name(True))
        if k == 'say':
            n[0] += 1; s = R.choice([0, 0, .6]); took += s
            if s: lines.append('SLOW %s' % s)
            lines.append('SAY ' + ' '.join('say%d-%d' % (n[0], i) for i in range(R.randint(1, 8))))
        if k == 'think': n[0] += 1; lines.append('THINK thought %d of it' % n[0])
    s = R.choice([0, 1.5, 3]); took += s
    lines += ['SLOW %s' % s, 'SAY ' + ' '.join('v%d-%d' % (q, i) for i in range(R.choice([1, 20, 40]))) + ' end-%d' % q]
    return '\n'.join(lines), took


def over(q, wait=40):
    """The agent said the turn's last word (by its own file)."""
    end = time.time() + wait
    while time.time() < end:
        for f in rollouts(r):
            if re.search(r'"type":"agent_message".{0,4000}end-%d"|"text":"[^"]*end-%d"' % (q, q), open(f).read()): return True
        time.sleep(.2)
    return False


missing = set()
def look(when):
    end = time.time() + 6
    while True:
        why, gone, left = compare(r, id)
        if not (why or left) or time.time() > end: break
        time.sleep(.4)
    missing.update(gone)
    ok = check('%s %s seed %d %s' % (t, ids, seed, when), why + ('\n      without a result: %s' % left if left else ''))
    return ok


try:
    r.start(); id = None
    for q in range(1, turns + 1):
        text, took = turn(q)
        if id is None:
            mode = dict(skipPermissions=False, permissionMode='workspace') if 'esc' in opts else {}
            id = r.launch('codex', 'Q1 hello\nSAY zero end-1', transport=t, **mode); r.has(id, 'end-1', 40); r.settled(id); time.sleep(.5); continue
        r.say(id, text); began = time.time()
        plan = []
        if 'steer' in opts and R.random() < .7:
            w = R.uniform(.2, max(.3, took - .3)); time.sleep(w); r.say(id, 'Q%d00 by the way' % q); plan.append('steer %.1f' % w); time.sleep(1.0)
        kills = R.choice([1, 1, 2]) if R.random() < .9 else 0
        for k in range(kills):
            # Not before the agent has the message (known, see BRIEF).
            at = max(.5, R.uniform(.3, took + .5) * (k + 1) / kills) + began - time.time()
            if at > 0: time.sleep(at)
            r.kill(); off = R.uniform(0, .3) if 'long' not in opts else took + 1; plan.append('kill %.1f off %.1f' % (time.time() - began, off))
            if 'dead' in opts and R.random() < .5:
                for pid in filter(str.isdigit, os.listdir('/proc')):
                    try:
                        c = open('/proc/%s/cmdline' % pid, 'rb').read(); e = open('/proc/%s/environ' % pid, 'rb').read()
                    except OSError: continue
                    if ('HOME=' + r.home).encode() in e and int(pid) != r.fake.pid and b'cody_model' not in c and b'cody' in e:
                        try: os.kill(int(pid), 9)
                        except OSError: pass
                plan[-1] += ' agent dead'
            time.sleep(off); r.start()
        dead = any('dead' in p for p in plan)
        if R.random() < .4 and kills and not dead:
            r.say(id, 'Q%d01 right after' % q); plan.append('say right after')
        if dead:
            time.sleep(1)
            if r.row(id).get('mode') in ('stopped', None, 'ended') or True:
                try: r.launch('codex', 'Q%d02 again\nSAY back end-%d' % (q, q), resume=id, transport=t)
                except Refused as e: print('resume:', e)
        log.append((q, plan)); over(q); r.settled(id, 20); time.sleep(.6)
        if not look('turn %d of %.1f s: %s' % (q, took, ', '.join(plan))): print('      prompt: ' + text.replace('\n', ' | '))
    r.end(id); time.sleep(1); look('stopped')
    r.restart(); look('started again')
    r.anew(); look('imported anew')
    print('only in the file and not shown: %s' % sorted(missing)); print('%s: %d bad' % (sys.argv[1:], len(bad)))
finally: r.close()
