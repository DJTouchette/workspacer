#!/usr/bin/env python3
"""A Codex and a Claude side by side in one folder, both at work as the engine is killed (or stopped) and started:
each chat against its own file, against an import, and without a word of the other.
   side.py <codex's transport> <claude's transport> <seed> [turns=4]"""
import sys
sys.argv, args = ['walk.py'], sys.argv[1:]
from walk import *
tx, tl, seed, turns = args[0], args[1], int(args[2]), int((args[3:] or [4])[0]); R = random.Random('-'.join(args[:3]))
ids = R.choice(['unique', 'turn']); r = WalkRig('side-%s-%s-%d' % (tx, tl, seed), ids); S_ = {'codex': tx, 'claude': tl}; id, n, log = {}, [0], []
NAME = 'side %s %s %d' % (tx, tl, seed)


def script(p):
    out = ['from-%s' % p]
    for _ in range(R.randint(1, 4)):
        n[0] += 1; k = R.choice(['tool', 'tool', 'same', 'slow'])
        out.append({'tool': 'TOOL echo m-%s-%d' % (p, n[0]), 'same': 'TOOL echo m-1', 'slow': 'TOOL sleep .6; echo m-%s-%d' % (p, n[0])}[k])
    out.append('SLOW %s' % R.choice([0, 1, 2.5])); n[0] += 1
    out.append('SAY ' + R.choice(['ok', ' '.join('%s-w%d-%d' % (p, n[0], i) for i in range(R.choice([3, 30])))])); return '\n'.join(out)


def claude_file():
    f = r.row(id['claude']).get('transcript_path') or ''
    fs = [f] if os.path.exists(f) else glob.glob(r.home + '/.claude/projects/*/*.jsonl'); out, said = [], {}
    if len(fs) != 1: print('note claude files', fs)
    for l in open(fs[-1]):
        x = json.loads(l); m = x.get('message') or {}; c = m.get('content')
        if x.get('isMeta') or x.get('isSidechain') or x['type'] not in ('user', 'assistant'): continue
        for b in [{'type': 'text', 'text': c}] if isinstance(c, str) else c or []:
            if b['type'] == 'text': out.append(('U' if x['type'] == 'user' else 'A', b['text'].strip()))
            if b['type'] == 'tool_use': out.append(('C', b['input'].get('command')))
            if b['type'] == 'tool_result': out.append(('R', re.sub(r'\s+', ' ', str(b['content']))[:60].strip()))
    return out


def codex_file(): return [(k, t.strip().split('from-codex')[-1] if k == 'U' else t.strip()) for k, t in of_file(r, rollouts(r)[-1]) if k in 'UA']
def short(l, all_):
    K = {'user_message': 'U', 'assistant_text': 'A', 'tool_use': 'C', 'tool_result': 'R'}; out = []
    for k, _, t in l:
        if k not in K or not all_ and K[k] in 'CR': continue
        if k == 'tool_use': t = json.loads(t.split(' ', 1)[1]).get('command')
        if k == 'tool_result': t = re.sub(r'\s+', ' ', t.split(' ', 1)[1])[:60]
        out.append((K[k], t.strip().split('from-codex')[-1] if k == 'user_message' and not all_ else t.strip()))
    return out


def look(when):
    for p in id:
        why = '?'; end = time.time() + 6
        want = flat(j.says(id[p]))
        while True:
            chat = flat(whole(r, id[p])); f = claude_file() if p == 'claude' else codex_file()
            a, b = short(chat, p == 'claude'), f
            why = '' if chat == want else w.show(chat, want)
            if a != b: why += '\n      its own file:\n' + diff(a, b, True)
            o = {'codex': 'claude', 'claude': 'codex'}[p]
            alien = [x for x in chat if re.search(r'from-%s|%s-w|m-%s' % (o, o, o), x[2])]
            if alien: why += '\n      words of the other: %s' % alien
            if not why or time.time() > end: break
            time.sleep(.4)
        check('%s %s %s' % (NAME, p, when), why + ('\n      ' + ' | '.join(log[-12:]) if why else ''))


class W: show = Walk.show
w = W(); j = None
def rest():
    for p in id:
        end = time.time() + 50; quiet = 0
        while time.time() < end and quiet < 6: quiet = quiet + 1 if r.row(id[p]).get('mode') in ('input', 'idle', 'stopped', None) else 0; time.sleep(.2)
        if quiet < 6: print('note', p, 'not at rest', r.row(id[p]).get('mode'))
    time.sleep(.8)
def say(p):
    t = script(p); mode = r.row(id[p]).get('mode') if p in id else 'new'
    if mode in ('new', 'stopped', None): id[p] = r.launch(p, t, resume=id.get(p), transport=S_[p])
    else: r.say(id[p], t)
    log.append('%s <- %r' % (p, t))
try:
    r.start(); j = Judge(r); base = j.says
    def says(id_):
        shutil.rmtree(j.home + '/.claude/projects', ignore_errors=True)
        if os.path.exists(r.home + '/.claude/projects'): shutil.copytree(r.home + '/.claude/projects', j.home + '/.claude/projects')
        return base(id_)
    j.says = says
    for q in range(1, turns + 1):
        first = not id
        for p in R.sample(['codex', 'claude'], 2): say(p); time.sleep(R.choice([0, 0, .5]))
        if first: [r.has(x, 'from-', 30, kind='user') for x in id.values()]
        time.sleep(2 if first else .8)
        for _ in range(R.choice([1, 1, 2, 3])):
            time.sleep(R.uniform(0, 1.5)); how, off = R.choice(['kill', 'kill', 'kill', 'term']), R.choice([0, .3, 2]); log.append('%s away %s' % (how, off))
            r.kill() if how == 'kill' else r.stop(); time.sleep(off); r.start()
        if R.random() < .4:
            p = R.choice(list(id))
            try: say(p)
            except Refused as e: log.append('refused %s' % str(e)[:80])
        rest(); look('turn %d' % q)
    for x in id.values():
        if r.row(x).get('mode') not in ('stopped', None): r.end(x)
    time.sleep(1); look('stopped'); r.restart(); look('started again')
    for p in list(id): say(p)
    time.sleep(1.5); rest(); look('resumed')
    check(NAME + ' no panic', '\n'.join(re.findall(r'.*panicked.*', open(r.root + '/serve.log').read())))
    print('%s %s: %d bad' % (NAME, ids, len(cody_lib.bad)))
finally:
    if j: j.close()
    r.close()
    if not cody_lib.bad: shutil.rmtree(r.root, ignore_errors=True); shutil.rmtree(j.root, ignore_errors=True)
