#!/home/user/rev/venv/bin/python3
"""The composer of a terminal around an interrupt: a person's draft is never rubbed out, and the app's next message goes out alone.
   drafts.py <case> [run]       drafts.py list
Steps: turn (waits 20 s for its first word), text (an answer in pieces), compact, mine (a command of the user's own), esc, int, a number: seconds,
"=abc" typed, "+abc" pasted, a key's name, rest: until the row is at its prompt, say: a message from the app, say@ms: the same while "q" is typed so many
ms after it. The draft (what was typed or pasted) has to be in the composer or in what Claude was sent; without one the message has to be alone."""
from lib import *
import pyte
KEYS = {'up': b'\x1b[A', 'down': b'\x1b[B', 'right': b'\x1b[C', 'left': b'\x1b[D', 'home': b'\x1b[H', 'end': b'\x1b[F', 'ctrl-home': b'\x1b[1;5H', 'ctrl-a': b'\x01', 'word': b'\x1b[1;5D', 'bs': b'\x7f', 'ctrl-c': b'\x03', 'enter': b'\r'}
CASES = {
    'plain': 'turn 3 esc rest say', 'plain-int': 'turn 3 int rest say', 'plain-compact': 'compact 4 esc rest say', 'waiting': 'turn 3 hold esc came',
    'before-typed': 'turn 2 =drafta 1 esc rest say', 'before-pasted': 'turn 2 +drafta 1 esc rest say', 'before-compact': 'compact 2 =drafta 1 esc rest say', 'before-int': 'turn 2 =drafta 1 int rest say',
    'during': 'turn 3 esc .15 =drafta rest say', 'during2': 'turn 3 esc .6 =drafta rest say', 'during-pasted': 'turn 3 esc .6 +drafta rest say', 'during-compact': 'compact 4 esc .5 =drafta rest say',
    'after-typed': 'turn 3 esc rest =drafta .3 say', 'after-pasted': 'turn 3 esc rest +drafta .3 say', 'after-compact': 'compact 4 esc rest =drafta .3 say', 'right-before': 'turn 3 esc rest =drafta say',
    'arrow-draft': 'turn 3 esc rest left left =drafta right .3 say', 'draft-arrow': 'turn 2 =drafta left left 1 esc rest say', 'bs': 'turn 3 esc rest bs bs .3 say',
    'left': 'turn 3 esc rest left left left left .3 say', 'up': 'turn 3 esc rest up .3 say', 'home': 'turn 3 esc rest home .3 say', 'word': 'turn 3 esc rest word .3 say', 'left-compact': 'compact 4 esc rest left left .3 say', 'left-early': 'turn 3 esc .3 left left rest say', 'ctrl-c': 'turn 3 esc rest ctrl-c .5 say',
    'history': 'rest up .3 say', 'history-text': 'text 3 esc rest up .3 say', 'history-first': 'turn 3 esc rest up up up up up .3 say', 'history-back': 'turn 3 esc rest up up up down .3 say', 'history-compact': 'compact 4 esc rest up up .3 say',
    'mine': 'mine 3 esc rest say', 'mine-args': 'mineargs 3 esc rest say', 'esc-twice': 'turn 3 esc .2 esc rest say', 'text': 'text 3 esc rest say', 'shell': 'shell 1 turn 3 esc rest say', 'shell-idle': 'shell 1 esc 2 say', 'long': 'longturn 3 esc rest say', 'many': 'manyturn 3 esc rest say',
    **{'race%d' % ms: 'turn 3 esc rest say@%d' % ms for ms in (0, 10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 130, 160, 180, 200, 210, 220, 230, 240, 250, 260, 270, 280, 300, 320, 350, 400)}, **{'burst%d' % ms: 'turn 3 esc rest burst@%d' % ms for ms in (0, 60, 100, 140, 180, 220, 260, 300)},
    'slow-typed': 'turn 3 esc rest slow@.5', 'slow-typed2': 'turn 3 esc rest slow@2', 'slow-none': 'turn 3 esc rest slow@none', 'stall-half': 'turn 3 esc rest stall@0.5', 'stall3': 'turn 3 esc rest stall@3', 'stall35': 'turn 3 esc rest stall@35', 'stall35-two': 'turn 3 esc rest stall2@35',
    'alt-enter': 'turn 2 =dra alt-enter =fta .5 esc rest say', 'alt-enter-after': 'turn 3 esc rest =dra alt-enter =fta .5 say', 'alt-enter-only': 'turn 3 esc rest alt-enter .5 say', 'backslash': 'turn 3 esc rest =dra\\ enter .3 =fta .5 say',
    'person': 'person 3 esc rest say', 'person-compact': 'pcompact 3 esc rest say', 'person-queued': 'turn 2 person 1 esc 1 esc rest say', 'glued': 'rest =abc .3 sayslow 3 esc rest say', 'up-old': 'turn 3 esc rest up up up up up up .3 say', 'up-person': 'person0 2 turn 3 esc rest up up up up up up .3 say',
    'size8': 'size8 3 esc rest say', 'size200': 'size200 3 esc rest say', 'size1100': 'size1100 3 esc rest say', 'size950': 'size950 3 esc rest say', 'tabs': 'tabs 3 esc rest say', 'compact-words': 'compactwords 4 esc rest say', 'compact-long': 'compactlong 4 esc rest say', **{'early%d' % ms: 'turn 3 esc rest early@%d' % ms for ms in (5, 30, 80)}}
case = sys.argv[1]
if case == 'list': print(' '.join(CASES)); sys.exit()
rig = ERig('drafts-%s-%s' % (case, (sys.argv[2:] or ['1'])[0]), retries=3); draft = ''; told = None


def composer():
    status, out = rig.http('GET', '/sessions/%s/output' % s.id); raw = next((v for v in out.values() if isinstance(v, str) and len(v) > 200), '') if isinstance(out, dict) else str(out)
    screen = pyte.Screen(120, 45); stream = pyte.ByteStream(screen)
    try: stream.feed(base64.b64decode(raw, validate=True))
    except Exception: stream.feed(raw.encode('utf8', 'replace'))
    ls = [l.rstrip().replace('\xa0', ' ') for l in screen.display]; r = [i for i, l in enumerate(ls) if l.count('─') > 60]; return ls[r[-2] + 1:r[-1]] if len(r) > 1 else ['?'] + [l for l in ls if l][-5:]
def burst(ms): time.sleep(ms / 1000); [(rig.raw(s.id, c.encode()), time.sleep(.025)) for c in 'qwertyuiop']
def claude():
    return [int(p) for p in filter(str.isdigit, os.listdir('/proc')) if s.id.encode() in (read('/proc/%s/cmdline' % p)) and ('HOME=' + rig.home).encode() in read('/proc/%s/environ' % p) and b'wks-shim' not in read('/proc/%s/cmdline' % p)]
def read(f):
    try: return open(f, 'rb').read()
    except OSError: return b''
def stall(at, two=False):
    """Claude stands still for `at` seconds from the message on (and a second message comes meanwhile)."""
    pids = claude(); [os.kill(p, 19) for p in pids]; told = message(); t0 = time.time()
    if two: time.sleep(1); print('  the second', rig.say(s.id, 'and-a-second one\nSAY second-done'))
    time.sleep(max(0, at - time.time() + t0)); [os.kill(p, 18) for p in pids]; rig.note('Claude goes on'); time.sleep(3)
    if two: until(lambda: 'second-done' in str(rig.requests()[-2:]), 20); print('  the second is at the model %d times, in the chat %d' % (sum('and-a-second' in str(r['turns'][-1:]) for r in rig.requests()), sum('and-a-second' in str(x) for k, x in rig.chat(s.id) if 'user' in k)))
    return told
def slow(at):
    """Claude stands still for 3 s from the message on; `q` is typed so many seconds after it."""
    pids = claude(); [os.kill(p, 19) for p in pids]; told = message(); t0 = time.time()
    if at != 'none': time.sleep(float(at)); rig.raw(s.id, b'q')
    time.sleep(max(0, 3 - time.time() + t0)); [os.kill(p, 18) for p in pids]; rig.note('Claude goes on'); return told
def message(ms=None, early=None):
    w, t = s.prompt(); told = (w, t); rig.note('message %s, row %s' % (w, rig.row(s.id).get('mode')))
    if early is not None: rig.raw(s.id, b'q'); time.sleep(early / 1000)
    th = threading.Thread(target=rig.raw, args=(s.id, b'q')) if ms is not None else None; at = threading.Timer(ms / 1000, th.start) if th else None
    at and at.start(); print('  told', rig.say(s.id, t)); return told


try:
    os.makedirs(rig.home + '/.claude/commands', exist_ok=True); open(rig.home + '/.claude/commands/mine.md', 'w').write('---\ndescription: of the user\n---\nThe text of my command $ARGUMENTS\nWAIT 20\nSAY said-mine\n')
    rig.start(); s = S(rig, 'aa', 'pty').begin(); rig.http('POST', '/sessions/%s/resize' % s.id, {'cols': 120, 'rows': 45}); rig.watch(s.id); s.turn(); time.sleep(1.2); n = len(rig.requests())
    for step in CASES[case].split():
        if re.fullmatch(r'[\d.]+', step): time.sleep(float(step))
        elif step in ('turn', 'longturn', 'manyturn'): w, t = s.prompt({'turn': ['WAIT 20'], 'longturn': ['l' * 1500, 'WAIT 20'], 'manyturn': ['line %d' % i for i in range(40)] + ['WAIT 20']}[step]); rig.say(s.id, t)
        elif step == 'text': w, t = s.prompt(['PIECES 60', 'SLOW 20']); rig.say(s.id, t)
        elif step == 'shell': w, t = s.prompt(['CALL Bash {"command": "sleep 60", "run_in_background": true}']); rig.say(s.id, t); rig.has(s.id, 'said-' + w); rig.settled(s.id)
        elif step == 'compact': rig.compacts(wait=20); rig.say(s.id, '/compact')
        elif step in ('mine', 'mineargs'): rig.say(s.id, '/mine' + ' with words' * (step != 'mine'))
        elif step == 'esc': rig.esc(s.id)
        elif step == 'int': rig.interrupt(s.id)
        elif step == 'rest': ok = until(lambda: rig.row(s.id).get('mode') == 'input', 12, .05) is True; say_(ok, 'at its prompt'); rig.note('composer %s' % composer())
        elif step == 'hold': told = message()
        elif step == 'came': pass
        elif step == 'say': rig.compacts(); told = message()
        elif step.startswith('say@'): draft += 'q'; told = message(ms=int(step[4:]))
        elif step.startswith('burst@'): draft += 'qwertyuiop'; th = threading.Thread(target=burst, args=(int(step[6:]),)); th.start(); told = message(); th.join()
        elif step.startswith('slow@'): draft += 'q' * (step != 'slow@none'); told = slow(step[5:])
        elif step.startswith('stall'): told = stall(float(step.split('@')[1]), step.startswith('stall2'))
        elif step == 'alt-enter': rig.raw(s.id, b'\x1b\r'); draft += '\n' if draft else ''; time.sleep(.1)
        elif step in ('person', 'person0', 'pcompact'):
            lines = {'person': 'ask-person\nWAIT 20\nSAY said-person', 'person0': 'ask-person\nSAY said-person', 'pcompact': '/compact'}[step]; step == 'pcompact' and rig.compacts(wait=20); [(rig.raw(s.id, c.encode() if c != '\n' else b'\x1b\r'), time.sleep(.015)) for c in lines]; time.sleep(.3); rig.raw(s.id, b'\r'); draft = 'ask-person' if step == 'person' else '/compact' if step == 'pcompact' else ''; rig.note('a person sent ' + repr(lines))
        elif step.startswith('size'): w, t = s.prompt({'size8': ['l%d' % i for i in range(8)], 'size200': ['line %d of many' % i for i in range(200)], 'size1100': ['x' * 1100], 'size950': ['y' * 950]}[step] + ['WAIT 20']); rig.say(s.id, t)
        elif step == 'tabs': w, t = s.prompt(['a\tb  c   ', '   d\u00e9 \u65e5\u672c \U0001f600', '', 'WAIT 20']); rig.say(s.id, t)
        elif step in ('compactwords', 'compactlong'): rig.compacts(wait=20); rig.say(s.id, '/compact keep the names' + ' and more words' * 100 * (step != 'compactwords'))
        elif step == 'sayslow': w, t = s.prompt(['WAIT 20']); rig.say(s.id, t); draft = 'abc'
        elif step.startswith('early@'): draft += 'q'; told = message(early=int(step[6:]))
        elif step[0] == '=': draft += step[1:]; [(rig.raw(s.id, c.encode()), time.sleep(.01)) for c in step[1:]]
        elif step[0] == '+': draft += step[1:]; rig.raw(s.id, b'\x1b[200~' + step[1:].encode() + b'\x1b[201~')
        else: rig.raw(s.id, KEYS[step]); time.sleep(.1)
    for t_, e, p in rig.hooks():
        if e in ('UserPromptSubmit', 'PreCompact'): last = (e, p.get('prompt'), p.get('custom_instructions'), p.get('trigger')); said_ = [t for t in [globals().get('t')] if t]; print('  hook %s' % repr(last)[:260], 'length', len(last[1] or last[2] or ''))
    w, text = told; ok = until(lambda: any('ask-' + w in str(r['turns'][-3:]) for r in rig.requests()[n:]), 25) is True; time.sleep(2.5); print('  composer afterwards', composer())
    sent = [(r['message']['content'] if isinstance(r['message']['content'], str) else '\n'.join(p.get('text') or '' for p in r['message']['content'])) for r in map(json.loads, rig.last_rows(10 ** 6)) if r.get('type') == 'user' and not r.get('isMeta') and not r.get('isCompactSummary')]
    mine = [t for t in sent if 'ask-' + w in t]; say_(ok and len(mine) == 1, 'the message reached Claude, once', [ok, mine, sent[-2:]]); print('  sent: %r' % mine)
    if draft: where = 'in the composer' if draft in '\n'.join(composer()) else 'in what was sent' if any(draft in t for t in sent[-3:]) else None; say_(where, 'the draft is still somewhere', [draft, composer(), sent[-3:]]); print('  draft:', where)
    elif not case.startswith('history'): say_([t.strip() for t in mine] == [text], 'the message went out alone', mine)
    print('  made here:', rig.made()); say_(until(lambda: rig.row(s.id).get('mode') == 'input', 30, .1) is True, 'rests in the end', rig.row(s.id).get('mode')); rig.arrives(s) if not draft and not case.startswith('history') else None
finally: finish(rig, case)
