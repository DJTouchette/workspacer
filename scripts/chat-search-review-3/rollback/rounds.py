"""Head -> older engine -> head, again and again, with random chats, messages, rewinds, /clear, deletes, stops and kill -9 on both; an oracle knows what must be there.
   rounds.py SEED ROUNDS OLD[,OLD2] [kind,kind...] [--calm: no kill -9, no message in flight] [--noclear] [--back: more rewinds] [--update: begins on OLD, as a plain update does] [--chain: head -> OLD -> OLD2 -> head in each round]      source kit/env.sh first"""
import sys
from lib import *

seed, n, olds = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3].split(',')
opts = [a for a in sys.argv[4:] if a.startswith('--')]; rest = [a for a in sys.argv[4:] if not a.startswith('--')]
KINDS = rest[0].split(',') if rest else ['claude', 'claude-pty', 'codex', 'codex-pty', 'opencode', 'pi', 'pi-pty', 'copilot', 'antigravity', 'acp']
calm = '--calm' in opts
r = random.Random(seed); home = '%s/rounds-%d' % (ROOT, seed); shutil.rmtree(home, ignore_errors=True); os.makedirs(home)
o = Oracle(); faults = 0


def idle(e, ids, wait=40):
    for id in ids:
        last = o.s[id]['codes'][-1:] if id in o.s else []
        end = [x + ':' + c for c in last for x in ('a',) + (('b',) if o.s[id]['kind'] not in ('antigravity', 'acp') else ())]
        def done():
            if e.mode(id) not in ('input', 'stopped', 'idle'): return False
            got = said(e.items(id)); return isinstance(got, list) and all(x in got for x in end)
        if not e.until(done, wait): print('   ! %s %s on %s: mode %s, chat ends %s' % (o.s[id]['kind'], id[:8], e.v, e.mode(id), str(said(e.items(id)))[-200:]), flush=True)


def new(e, kind):
    id, c = str(uuid.uuid4()), code(r); st, rep = e.launch(kind, id, 'please zu%s now' % c)
    if st >= 300: print('   ! launch %s on %s: %s %s' % (kind, e.v, st, str(rep)[:200]), flush=True); return
    o.s[id] = dict(kind=kind, codes=[c], gone=[], by=[e.v]); return id


def more(e, id):
    s, c = o.s[id], code(r); text = 'please zu%s now' % c
    st, rep = e.say(id, text) if e.mode(id) not in ('stopped', None) else e.launch(s['kind'], id, text, resume=True)
    if st >= 300: print('   ! more %s on %s (%s): %s %s' % (s['kind'], e.v, e.mode(id), st, str(rep)[:200]), flush=True); return
    s['codes'].append(c); s['by'].append(e.v); return id


def back(e, id):
    """Takes the last one or two messages back, then says another (a rewind alone is in no file of Claude's)."""
    s = o.s[id]; k = r.randrange(1, len(s['codes'])); c = s['codes'][k]
    if s['kind'].startswith('codex'):
        u = [i for i in e.items(id) if i['kind'] == 'user_message' and 'zu' + c in i['text']]
        st, rep = e.get('/sessions/%s/revert' % id, {'user_message_id': u[0].get('uuid')}) if u else (0, 'no item')
        if st != 200: print('   ! revert %s on %s: %s %s' % (s['kind'], e.v, st, str(rep)[:150]), flush=True); return
    else: e.say(id, '/rewind please zu%s now' % c); time.sleep(.5)
    s['gone'] += s['codes'][k:]; s['codes'], s['by'] = s['codes'][:k], s['by'][:k]; time.sleep(.5)
    return more(e, id)


def some(e, label):
    """Random things on the engine e."""
    log, busy = [], []
    for kind in r.sample(KINDS, min(len(KINDS), r.randrange(1, 4))): busy.append(new(e, kind)); log.append('new ' + kind)
    for id in r.sample(list(o.s), min(len(o.s), 4)):
        if id in busy: continue
        s = o.s[id]; what = r.choice(['back', 'back', 'more', 'delete', 'more' if '--noclear' in opts else 'clear'] if '--back' in opts else ['more', 'more', 'back', 'delete', 'clear'])
        running = e.mode(id) not in ('stopped', None)
        if what == 'back' and (len(s['codes']) < 2 or not running or s['kind'] not in ('claude-pty', 'codex') or s.get('cleared')): what = 'more'
        if what == 'clear' and (s['kind'] not in ('claude', 'claude-pty') or not running or '--noclear' in opts): what = 'more'
        if what == 'delete' and len(o.s) < 5: what = 'more'
        log.append('%s %s %s' % (what, s['kind'], id[:4]))
        if what == 'delete':
            if running and not e.end(id): print('   ! did not stop', s['kind'], id[:8])
            time.sleep(.5); st, rep = e.get('/sessions/%s/forget' % id, {})
            if st != 200 or 'chat_left' in str(rep): print('   ! forget %s on %s: %s %s' % (s['kind'], e.v, st, str(rep)[:200]), flush=True)
            if st == 200: o.deleted[id] = (s['kind'] + ' deleted on ' + e.v, s['codes'] + s['gone']); del o.s[id]
        else:
            if what == 'clear': e.say(id, '/clear'); time.sleep(.8); s['cleared'] = True
            busy.append((back if what == 'back' else more)(e, id))
    idle(e, [b for b in busy if b])
    for id in list(o.s):
        if r.random() < .3 and e.mode(id) not in ('stopped', None): e.end(id)
    print('   %s: %s' % (label, '; '.join(log)), flush=True)


def leave(e):
    how = 'stop' if calm or r.random() < .5 else 'kill'
    if how == 'kill' and r.random() < .6:
        run = [i for i in o.s if e.mode(i) not in ('stopped', None)]
        for id in r.sample(run, min(2, len(run))): more(e, id); o.s[id]['flying'] = o.s[id]['codes'][-1]; print('   in flight: %s %s' % (o.s[id]['kind'], id[:4]))
        time.sleep(r.random() * 1.5)
    w = e.warnings()
    (e.stop if how == 'stop' else e.kill)(); print('   %s %s%s' % (how, e.v, '  warnings: %s' % w[-3:] if w else ''), flush=True)


def landed(e):
    """A message sent right before a kill -9 that no agent got is nowhere, and may be (documented for Claude and Codex)."""
    for id, s in o.s.items():
        c = s.pop('flying', None)
        if not c or e.until(lambda: 'zu' + c in json.dumps(e.items(id)), 8): continue
        at = subprocess.run(['grep', '-rl', '--exclude=engine.log', 'zu' + c, home], capture_output=True, text=True).stdout.split()
        print('   the message in flight of %s %s is not in the chat; in files: %s' % (s['kind'], id[:8], [x[len(home):] for x in at]), flush=True)
        if not [x for x in at if '/.claude/' in x or '/.codex/' in x]: s['codes'].remove(c)


def after(label):
    """Raw bytes of what is gone, and whether both files are sound."""
    global faults
    gone = [c for s in o.s.values() for c in s['gone']]; dele = [c for d in o.deleted.values() for c in d[1]]
    for what, cs in (('taken back', gone), ('deleted', dele)):
        hit = raw_has(home, cs, ('chats.db',) if what == 'taken back' else ('chats.db', 'state.db'))
        if hit: print('      BYTES of %s text: %s' % (what, {f: [(c, next((d[0] for d in o.deleted.values() if c in d[1]), '')) for c in w] for f, w in hit.items()}), flush=True); faults += 1
    for name in ('chats.db', 'state.db'):
        if sound(home, name) != 'ok': print('FAIL  %s is damaged: %s' % (name, sound(home, name))); faults += 1


try:
    e = Engine(olds[0] if '--update' in opts else NEW, home)
    for k in range(n):
        some(e, 'round %d %s' % (k, e.v)); leave(e)
        for v in (olds if '--chain' in opts else [r.choice(olds)]):
            e = Engine(v, home); print('   %s up in %ss%s' % (e.v, e.ready, ' PROBLEM ' + e.problem if e.problem else ''), flush=True)
            if e.problem: faults += 1
            landed(e)
            faults += len(o.check(e, 'round %d on %s' % (k, e.v), wait=6, search=v in ('head', 'fc')))
            some(e, 'round %d %s' % (k, e.v)); leave(e)
        e = Engine(NEW, home)
        if e.problem: print('FAIL', e.problem); faults += 1
        landed(e)
        faults += len(o.check(e, 'round %d back on head' % k))
        t = time.time()
        while behind(home) != 0 and time.time() - t < 40: time.sleep(.5)
        print('   index whole %.0fs after the start, warnings %s' % (time.time() - e.t0, e.warnings()[-3:]), flush=True)
        time.sleep(2); after('round %d' % k)
    faults += len(o.check(e, 'the end')); e.stop(); after('stopped')
finally:
    try: e.kill()
    except Exception: pass
    kill_all(home); print('SEED', seed, olds, 'FAULTS', faults)
    if not faults: shutil.rmtree(home, ignore_errors=True)
