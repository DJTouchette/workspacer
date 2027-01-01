#!/usr/bin/env python3
"""A random tree of Codex chats in which most turns have an engine killed in them (and a call only the rollout has), with
forks (also at a message, of forks), going back (also killed right behind it), /compact, stops and resumes. Each chat is
compared with what was said in it, the agent's memory too, and at the end all with an import.
   walk.py <stream|pty> <seed> [ops=18] [ids] [from149|from155|from160: begun with that Codex, updated on the way; COV_CLIS: another one for all]
   [back: mostly going back, with a kill, a stop or an end right behind it, read at once; miss: at the end files of the threads are missing for a while]
   [plain: without forks made in a turn, and without what is done outside of Workspacer]"""
from hist_lib import *
t, seed = sys.argv[1], int(sys.argv[2]); ops = int((sys.argv[3:] or [18])[0]); ids = (sys.argv[4:] or ['unique'])[0]
R = random.Random(seed); r = HistRig('walk-%d-%s' % (seed, ids), t, ids); has, alive, names, n, history = {}, set(), {}, [200], []; part = {}   # part: the turn a fork was made in, of which it may have any beginning


def shown(id):
    out = []
    for k, x in plain(whole(r, id)):
        if k == 'user_message': out.append('U' + re.sub(r'\D.*', '', x[1:], flags=re.S))
        elif k == 'tool_use': out.append('C' + mark(x)[2:])
        elif k == 'assistant_text': out.append('A' + (x.split('end-')[-1] if 'end-' in x else repr(x[:60])))
        elif k not in ('tool_result', 'compaction'): out.append('%s:%s' % (k, x[:200]))
    return out


def want(id): return [x for q, calls in has[id] for x in ['U%d' % q] + ['C' + c for c in calls] + ['A%d' % q]]
def parted(id, l):
    """`l` without what it has of the turns this or what it was forked from was forked in, and what is wrong with that."""
    why = ''
    for q in part.get(id, ()):
        if q not in [x for x, _ in has[id]]: continue
        mine = lambda x: x in ('U%d' % q, 'C%d1' % q, 'Cfo-%d' % q, 'C%d2' % q, 'A%d' % q) or x.startswith("A'a%d" % q)
        own = [x for x in l if mine(x) and x[1] != "'"]; whole_ = ['U%d' % q, 'C%d1' % q, 'Cfo-%d' % q, 'C%d2' % q, 'A%d' % q]; it = iter(whole_)
        if own[:1] != whole_[:1] or not all(x in it for x in own): why += '      the turn of the fork: %s' % own
        l = [x for x in l if not mine(x)]
    return l, why


def look(id, when, wait=6):
    """The call only the file has may be missing where no engine missed any of the turn."""
    f = lambda l: [x for x in parted(id, l)[0] if not x.startswith('Cfo-')]; end = time.time() + wait
    while f(shown(id)) != f(want(id)) and time.time() < end: time.sleep(.3)
    got, why = parted(id, shown(id)); miss = [x for x in want(id) if x.startswith('Cfo-') and x not in got]; w = [x for x in parted(id, want(id))[0] if x not in miss]
    return check('%s %d %s: %s' % (t, seed, names[id], when), why if got == w else '      want %s\n      got  %s\n      after %s' % (' '.join(w), ' '.join(got), history[-6:]))


def turn(id, kills, fork=False):
    n[0] += 1; q = n[0]; at = len(r.requests()); calls = ['%d1' % q, 'fo-%d' % q, '%d2' % q]; has[id].append((q, calls))
    try: r.row(id).get('mode') == 'stopped' and print('   (stopped by itself: %s)' % names[id], r.resume(id))
    except Refused: pass
    r.say(id, 'Q%d x\nTOOL echo m-%d1\nWAIT %s\nCALL view_image {"path": "/m-fo-%d.png"}\nTOOL echo m-%d2\nSLOW %s\nSAY a%d b c d e f end-%d' % (q, q, 2.5 if kills else 0, q, q, 5 if fork else 1.5, q, q)); f = None
    if fork: time.sleep(R.choice([.6, 1.5, 3, 4, 5])); f = r.bus('launch.fork', {'sessionId': id})['sessionId']; has[f] = list(has[id]); part[f] = part.get(id, set()) | {q}; names[f] = 'm%d<%s' % (len(names), names[id].split('<')[0]); alive.add(f); r.until(lambda: os.path.exists(r.home + '/.workspacer/codex-threads/%s.json' % f), 30); time.sleep(1)   # a kill before the fork has its thread: forkkill.py
    # One sent just before a kill can be lost (documented): the model has it first.
    kills and (r.until(lambda: any('Q%d x' % q in y for x in r.requests(at) for _, y in x['turns']), 20) or check('%s: turn %d reaches the model' % (names[id], q), '      no'))
    for _ in range(kills): time.sleep(R.choice([.5, .8, 1.5, 2.6])); r.restart()
    if not r.has(id, 'end-%d' % q, 40): check('%s: turn %d ends' % (names[id], q), '      %s' % shown(id))
    r.settled(id, 20); last = [x for x in r.requests(at) if any('Q%d x' % q in y for _, y in x['turns'])]
    if fork: return f
    memory = [int(m) for role, y in last[-1]['turns'] if role == 'user' for m in re.findall(r'^Q(\d+) x', y, re.M)] if last else None
    if memory != [q for q, _ in has[id]] and not part.get(id): check('%s %d %s: what the agent remembers' % (t, seed, names[id]), '      want %s got %s' % ([q for q, _ in has[id]], memory))


def mid(id, q): return next(i.get('uuid') or i.get('message_id') for i in r.items(id) if i['kind'] == 'user_message' and re.search(r'Q%d x' % q, i['text']))
def resume(id):
    if id not in alive: r.resume(id); alive.add(id)


NEW = rig_module.CLIS; OLD_ = next((a[4:] for a in sys.argv if a.startswith('from')), None); UP = R.randrange(3, ops - 3) if OLD_ else -1
if OLD_: rig_module.CLIS = '/home/user/rev/cli%s/node_modules/.bin' % OLD_
try:
    r.start(); id = r.first('Q100 x\nTOOL echo m-1001\nSAY end-100', 'end-100'); has[id] = [(100, ['1001'])]; alive.add(id); names[id] = 's0'; turn(id, 1); look(id, 'two turns')
    for step in range(ops):
        if step == UP:
            [r.end(x) for x in list(alive)]; r.stop(); alive.clear(); rig_module.CLIS = NEW; r.start(); history.append(('update',)); print('   Codex is updated', flush=True); [look(x, 'Codex updated') for x in has]
        id = R.choice(list(has)[-4:]); op = R.choice(['say', 'say', 'say', 'twice', 'fork', 'forkat', 'back', 'back', 'killback', 'stop', 'compact'] + ['midfork', 'midfork', 'out', 'outback', 'outcompact'] * ('plain' not in sys.argv))
        if 'back' in sys.argv and R.random() < .65: op = R.choice(['back', 'killback', 'killback', 'stopback', 'endback', 'backback', 'outback', 'fork', 'forkat', 'compact'])
        if 'fork' in op and len(has) > 7: op = 'back'
        if op in ('back', 'killback', 'stopback', 'endback', 'backback', 'forkat', 'outback') and len(has[id]) < 2: op = 'say'
        if op == 'stop' and id not in alive: op = 'say'
        history.append((op, names[id], [q for q, _ in has[id]]))
        try:
            if op in ('say', 'twice'): resume(id); turn(id, 1 + (op == 'twice'))
            if op == 'compact': resume(id); r.http('POST', '/sessions/%s/compact' % id, {}); time.sleep(1); r.settled(id); turn(id, 1)
            if op in ('back', 'killback', 'stopback', 'endback', 'backback'):
                for again in range(1 + (op == 'backback') * 2):
                    if len(has[id]) < 2: break
                    resume(id); q = R.choice([q for q, _ in has[id]][1:]); history[-1] += (q,); gone = {'U%d' % x for x, _ in has[id]}; r.revert(id, mid(id, q)); has[id] = has[id][:[x for x, _ in has[id]].index(q)]
                    gone -= {'U%d' % x for x, _ in has[id]}
                    if op != 'back': time.sleep(R.choice([0, 0, .02, .1, .3]))
                    if op == 'killback' or op == 'backback' and R.random() < .5: r.restart()
                    if op == 'stopback': r.stop(); alive.clear(); r.start()
                    if op == 'endback': r.end(id); alive.discard(id)
                    now = [x for x in shown(id) if x in gone]; check('%s %d %s: %s, read at once' % (t, seed, names[id], op), '' if not now else '      %s is there, after %s' % (now, history[-4:]))
                    look(id, 'right after going back to %d' % q)
                if R.random() < .7: resume(id); turn(id, R.choice([0, 1, 1]))
            if op in ('fork', 'forkat'):
                p = {'sessionId': id}; keep = list(has[id])
                if op == 'forkat': resume(id); q = R.choice([q for q, _ in has[id]][1:]); history[-1] += (q,); p['atMessageId'] = mid(id, q); keep = keep[:[x for x, _ in keep].index(q)]
                f = r.bus('launch.fork', p)['sessionId']; has[f] = keep; part[f] = set(part.get(id, ())); names[f] = 's%d<%s' % (len(names), names[id].split('<')[0]); alive.add(f); r.until(lambda: os.path.exists(r.home + '/.workspacer/codex-threads/%s.json' % f), 30); r.settled(f, 20); time.sleep(1); look(f, 'forked'); look(id, 'the forked one is as before'); id = f
                if R.random() < .8: turn(id, 1)
            if op == 'midfork':
                resume(id); f = turn(id, R.choice([0, 1]), True); r.settled(f, 20); look(id, 'forked in a turn'); [r.restart, lambda: (r.end(f), time.sleep(1), r.resume(f)), lambda: turn(f, 1)][R.randrange(3)](); time.sleep(1); look(f, 'the fork of a turn')
            if op.startswith('out'):
                if id in alive: r.end(id); alive.discard(id); time.sleep(.7)
                away = R.random() < .5; away and (r.stop(), alive.clear()); o = Outside(r, thread_of(r, id))
                if not o.is_in: check('%s: a Codex outside gets the thread' % names[id], '      no'); o.close(); away and r.start(); continue
                if op == 'outback': k = R.randrange(1, len(has[id])); history[-1] += (k,); m = o.back('Q%d x' % has[id][-k][0]); has[id] = has[id] if 'error' in m else has[id][:-k]   # Codex 0.180 can't with a chat of before 0.155
                if op == 'outcompact': o.compact()
                if R.random() < .7 or op == 'out': n[0] += 1; q = n[0]; has[id].append((q, ['%d1' % q])); o.turn('Q%d x\nTOOL echo m-%d1\nSAY end-%d' % (q, q, q))
                o.close(); away and r.start()
            if op == 'stop': r.end(id); alive.discard(id); time.sleep(.7)
        except (Refused, StopIteration) as e: 'requires experimentalApi' in str(e) or 'only supports paginated' in str(e) or check('%s %d %s: %s' % (t, seed, names[id], history[-1]), '      refused: %r' % str(e)[:300])
        look(id, op)
    r.restart(); [look(x, 'all, killed and up') for x in has]
    if 'miss' in sys.argv:
        for x in list(alive): r.end(x)
        alive.clear(); time.sleep(1); files = {f: open(f, 'rb').read() for f in rollouts(r)}
        for once in range(3):
            newest = {thread_of(r, x): None for x in has}; newest = {rollouts(r, th)[-1] for th in newest}; old_ones = sorted(set(files) - newest)   # without the newest the thread is an earlier one: gone.py last
            if not old_ones: break
            away = R.sample(old_ones, R.randint(1, len(old_ones))); r.stop(); [os.remove(f) for f in away]; once == 1 and forget_place(r); r.start(); r.http('POST', '/chats/import', {}); time.sleep(3); print('   missing', len(away), 'of', len(files)); [look(x, 'with files missing (%d)' % once) for x in has]
            r.stop(); [open(f, 'wb').write(files[f]) for f in away]; r.start(); r.http('POST', '/chats/import', {}); time.sleep(3); [look(x, 'they are back (%d)' % once) for x in has]
    judge(r, list(has), '%s %d' % (t, seed))
    for x in list(has)[:2]: alive.discard(x); resume(x); turn(x, 1); look(x, 'resumed after the import, a turn with a kill')
    print(history); done(r)
finally: r.close()
