#!/usr/bin/env python3
"""B. Turns that must not be ended: Claude works, and its row has to say so all the time.
   works.py <case> [kill|update] [run number]      works.py list: the cases
Prints each time the row was outside a working mode while Claude worked, each end that missed_ends.rs made in that time, and
every state of Claude's own <config>/sessions/<pid>.json; then the next message has to arrive. bin/p13 tells what was so before."""
from lib import *
case = sys.argv[1]; away = next((x for x in sys.argv[2:] if x in ('kill', 'update')), None); run = next((x for x in sys.argv[2:] if x.isdigit()), '1')
name = 'works-%s-%s-%s' % (case, away, run); flag = ROOTS + '/' + name + '-' + BUILD + '/flag'; settings = None
if case.startswith('stop'):                                  # the user's own Stop hook: blocks once, at once or after 10 s; or only takes 10 s
    block = '[ -e F.on ] && [ ! -e F.did ] && { touch F.did; sleep %s; cat F.json; }; exit 0' % ('0' if case == 'stopblock' else '10')
    settings = {'hooks': {'Stop': [{'hooks': [{'type': 'command', 'timeout': 60, 'command': (block if 'block' in case else '[ -e F.on ] && sleep 10; exit 0').replace('F.', flag + '.')}]}]}}
if case == 'permission': settings = {'permissions': {'defaultMode': 'default'}}        # else Claude's own auto mode decides
rig = ERig(name, retries=10, settings=settings); a = b = None


def begin(): global a; a = time.time()
def own(): return rig.own()
def asked(text): return any(text in str(r['answer'].get('text')) for r in rig.requests())
def over(w, wait=240):
    """Until the answer `w` is given and Claude rests; that is the end of the time it works."""
    global b
    ok = until(lambda: asked(w), wait, .1) is True; until(lambda: any('"type":"assistant"' in r and w in r for r in rig.last_rows(12)), 150, .1); x = time.time(); until(lambda: own() in ('idle', 'shell'), 60, .05)
    idle = [t for t, f, v in rig.mine() if v.get('status') in ('idle', 'shell') and t >= x - .6]; b = min([time.time()] + idle); return ok or say_(False, 'the turn came to its end', rig.chat(rig.id)[-3:])
def middle(after):
    time.sleep(after)
    if away: rig.down(away, 3)
def turn(s, lines, mid=5, wait=240): w, t = s.prompt(lines); begin(); rig.say(s.id, t); rig.note('sent ' + w); middle(mid); over('said-' + w, wait)
def types(s, text): rig.raw(s.id, b'\x1b[200~' + text.encode() + b'\x1b[201~'); time.sleep(.25); rig.raw(s.id, b'\r'); rig.note('typed ' + text[:40])
def compacted(wait=150):
    """Until the compaction that began last is over: Claude's row of it is in the transcript."""
    global b
    n = len([r for r in rig.requests() if r['answer'].get('compaction')]); done = lambda: [t for t, f, v in rig.mine() if v.get('status') in ('idle', 'waiting') and t > a + 1.5]
    time.sleep(1.5); until(lambda: own() in ('idle', 'waiting') and any('Compacted' in r for r in rig.last_rows(12)), wait, .1); b = (done() or [time.time()])[-1]


def compact(s): rig.compacts(wait=90); begin(); rig.say(s.id, '/compact'); middle(30); compacted()
def compactslow(s): rig.compacts(slow=60); begin(); rig.say(s.id, '/compact'); middle(20); compacted()
def afterfail(s): rig.compacts(fail=400); rig.say(s.id, '/compact'); time.sleep(.5); until(lambda: rig.row(s.id).get('mode') == 'input', 8, .05); rig.compacts(wait=30); begin(); rig.say(s.id, '/compact'); rig.note('/compact again'); middle(10); compacted()
def afterfailquick(s): rig.compacts(fail=400, wait=1); rig.say(s.id, '/compact'); time.sleep(.7); until(lambda: own() == 'idle', 8, .01); rig.compacts(wait=30); begin(); types(s, '/compact'); middle(10); compacted()     # typed before the row heard of the failure
def others(s):
    rig.compacts(wait=40); begin(); rig.say(s.id, '/compact'); time.sleep(5)
    for c in ('/cost', '/model sonnet'): types(s, c); time.sleep(4)
    middle(1); compacted(60); rig.raw(s.id, b'\x1b'); time.sleep(1)                     # closes the question /model opened behind it
def escagain(s): rig.compacts(wait=40); rig.say(s.id, '/compact'); time.sleep(3); rig.esc(s.id); time.sleep(.4); rig.compacts(wait=30); begin(); rig.raw(s.id, b'\r'); rig.note('Enter: /compact again'); middle(10); compacted()
def oldoutput(s): begin(); rig.compacts(); rig.say(s.id, '/compact'); time.sleep(4); s.turn(check=False); s.turn(check=False); rig.compacts(wait=40); begin(); rig.say(s.id, '/compact'); middle(10); time.sleep(20); compacted()
def auto(s):
    w, t = s.prompt(); rig.compacts(wait=20, summary='It goes on:\nTOOL echo (its result is kept)\nTOOL sleep 12; echo after-%s\nTOOL echo more\nSAY said-%s' % (w, w)); begin()
    rig.say(s.id, 'ask-%s\nUSED 990000\nTOOL echo before; sleep 3\nTOOL echo second\nSAY said-%s' % (w, w)); middle(12); over('said-' + w); print('  compactions:', sum(r['answer'].get('compaction') is True for r in rig.requests()))
def autolate(s):                                            # the engine is away in the tool behind the compaction
    w, t = s.prompt(); rig.compacts(wait=8, summary='It goes on:\nTOOL echo (its result is kept)\nTOOL sleep 15; echo after-%s\nTOOL sleep 3\nSAY said-%s' % (w, w)); begin()
    rig.say(s.id, 'ask-%s\nUSED 990000\nTOOL echo before; sleep 1\nTOOL echo second\nSAY said-%s' % (w, w)); until(lambda: any('after-' + w in str(r['answer'].get('args')) for r in rig.requests()), 40); middle(3); over('said-' + w); print('  compactions:', sum(r['answer'].get('compaction') is True for r in rig.requests()))
def tool(s): turn(s, ['CALL Bash {"command": "sleep 125", "timeout": 300000}'], 30)
def toolend(s): turn(s, ['TOOL sleep 8', 'WAIT 15'], 6)       # its result comes while the engine is away
def bgagent(s): open(rig.log + '.note', 'w').write('12'); w, t = s.prompt(['CALL Agent {"description": "kid", "prompt": "TOOL sleep 40\\nSAY kid-done", "subagent_type": "general-purpose", "run_in_background": true}']); begin(); rig.say(s.id, t); middle(12); over('said-note', 90)
def bgshell(s):
    open(rig.log + '.note', 'w').write('15'); w, t = s.prompt(['CALL Bash {"command": "sleep 25", "run_in_background": true}']); rig.say(s.id, t); rig.has(s.id, 'said-' + w); rig.settled(s.id); middle(5)
    until(lambda: asked('said-note'), 60, .05); begin(); over('said-note', 60)                                                                      # the parent rests meanwhile; it works from the notice on
def fgagents(s): turn(s, ['PAR ' + json.dumps([['Agent', {'description': 'k%d' % i, 'prompt': 'TOOL sleep %d\nSAY kid-done' % (20 + 15 * i), 'subagent_type': 'general-purpose', 'run_in_background': False}] for i in (0, 1)]), 'WAIT 5'], 10)
def kidsmsg(s):                                             # subagents at work; the parent's end falls while the engine is away; then a message
    w, t = s.prompt(['PAR ' + json.dumps([['Agent', {'description': 'k%d' % i, 'prompt': 'TOOL sleep 40\nSAY kid-done', 'subagent_type': 'general-purpose', 'run_in_background': True}] for i in (0, 1)]), 'WAIT 5'])
    begin(); rig.say(s.id, t); until(lambda: any('par' in r['answer'] for r in rig.requests()), 15); time.sleep(4); (rig.down(away, 5) if away else None); time.sleep(5); print('  row while both work:', rig.row(s.id).get('mode'), 'background', rig.row(s.id).get('background_tasks')); v, u = s.prompt(['WAIT 3'])
    print('  said into that:', rig.say(s.id, u)); rig.came(v, u, 20); over('said-' + v, 30); time.sleep(40)
def permission(s):
    w, t = s.prompt(['TOOL python3 -c "open(chr(109)+\'ade.txt\', \'w\')"; rm -f nothing']); begin(); rig.say(s.id, t); print('  asked:', until(lambda: rig.row(s.id).get('mode') == 'approval', 15)); middle(60); time.sleep(120); print('  before the answer the row says', rig.row(s.id).get('mode')); r = rig.http('POST', '/sessions/%s/approve' % s.id, {'decision': 'yes'}); print('  approve:', str(r)[:200])
    if until(lambda: os.path.exists(rig.project + '/made.txt'), 4) is not True: rig.note('by key'); rig.raw(s.id, b'1')
    over('said-' + w, 30); say_(os.path.exists(rig.project + '/made.txt'), 'the tool ran')
def question(s):
    w, t = s.prompt(['CALL AskUserQuestion {"questions": [{"question": "Which one?", "header": "Pick", "multiSelect": false, "options": [{"label": "red", "description": "r"}, {"label": "blue", "description": "b"}]}]}']); begin(); rig.say(s.id, t); print('  asked:', until(lambda: rig.row(s.id).get('mode') == 'question', 15)); middle(20); time.sleep(40); print('  before the answer the row says', rig.row(s.id).get('mode')); rig.raw(s.id, b'1'); over('said-' + w, 30)
def retry(s): turn(s, ['RETRY 529 6'], 8)
def silent(s): turn(s, ['WAIT 120'], 30)
def pieces(s): turn(s, ['PIECES 100', 'SLOW 90'], 30)
def think(s): turn(s, ['THINK ' + 'hm ' * 50, 'PIECES 50', 'SLOW 20'], 6)
def stopon(s, last):
    w, t = s.prompt(); json.dump({'decision': 'block', 'reason': 'go on\nTOOL sleep 12\nSAY said-more'}, open(flag + '.json', 'w')); open(flag + '.on', 'w').write('1'); begin(); rig.say(s.id, t); middle(4); over(last or 'said-' + w, 60); os.remove(flag + '.on')
def stopblock(s): stopon(s, 'said-more')
def stopblockslow(s): stopon(s, 'said-more')
def stopslow(s): stopon(s, None)
def queued(s): w, t = s.prompt(['WAIT 8']); begin(); rig.say(s.id, t); time.sleep(3); v, u = s.prompt(['WAIT 20']); types(s, u); middle(9); over('said-' + v, 60)      # Claude's own queue
def queuedhere(s): w, t = s.prompt(['WAIT 8']); begin(); rig.say(s.id, t); time.sleep(3); v, u = s.prompt(['WAIT 20']); print('  said:', rig.say(s.id, u)); middle(9); over('said-' + v, 60)
def quick(s):
    bad = []; begin()
    for gap in (0, .1, .3, .6, .9, 1.1):
        w, t = s.prompt(); rig.say(s.id, t); until(lambda: '"text":"said-' + w in ''.join(rig.last_rows(8)), 20, .01); time.sleep(gap); v, u = s.prompt(['WAIT 4']); rig.say(s.id, u); until(lambda: 'ask-' + v in str(rig.requests()[-1:]), 15, .02); x = time.time(); over('said-' + v, 30); bad += [(gap, *r) for r in rig.rested(x + .3, b - .1)]
    say_(not bad, 'the row works in each second message', ['(gap, at, for, mode)', bad])
def twoproc(s): w, t = s.prompt(['WAIT 30']); begin(); rig.say(s.id, t); time.sleep(3); h = Hand(rig, '--resume', s.id); rig.note('a second claude in the same conversation'); middle(1); over('said-' + w, 60); h.quit(); time.sleep(1)
def twoprocfirst(s): h = Hand(rig, '--resume', s.id); rig.note('a second claude in the same conversation'); time.sleep(2); w, t = s.prompt(['WAIT 20']); begin(); rig.say(s.id, t); middle(5); over('said-' + w, 60); h.quit(); time.sleep(1)
def twoprocmsg(s):                                          # a second claude, begun while the first works; then a message from the app
    w, t = s.prompt(['WAIT 30']); begin(); rig.say(s.id, t); time.sleep(3); h = Hand(rig, '--resume', s.id); middle(4); v, u = s.prompt(); rig.note('row %s' % rig.row(s.id).get('mode')); print('  said:', rig.say(s.id, u)); over('said-' + w, 60); rig.came(v, u, 25); h.quit(); time.sleep(1)
def twoprocidle(s):                                         # the second one was there before, and is used by hand for nothing but a key
    h = Hand(rig, '--resume', s.id); time.sleep(1); w, t = s.prompt(['WAIT 25']); begin(); rig.say(s.id, t); time.sleep(5); h.type('/cost'); time.sleep(2); os.write(h.fd, b'\x1b'); middle(3); over('said-' + w, 60); h.quit(); time.sleep(1)
def kidsend(s):                                             # two subagents end; Claude goes on by itself, twice, each time 12 s without a word
    open(rig.log + '.note', 'w').write('12'); w, t = s.prompt(['PAR ' + json.dumps([['Agent', {'description': 'k%d' % i, 'prompt': 'TOOL sleep %d\nSAY kid-done' % (15 + 3 * i), 'subagent_type': 'general-purpose', 'run_in_background': True}] for i in (0, 1)])]); begin(); rig.say(s.id, t); middle(14); time.sleep(10); until(lambda: own() == 'idle' and sum(r['answer'].get('text') == 'said-note' for r in rig.requests()) >= 1 and time.time() - rig.mine()[-1][0] > 3, 60); global b; b = rig.mine()[-1][0]
def cleared(s): rig.say(s.id, '/clear'); time.sleep(3); turn(s, ['WAIT 20'], 5)
def resumed(s): rig.end(s.id); time.sleep(1); w, t = s.prompt(['WAIT 20']); begin(); rig.launch('claude', t, resume=s.id, transport='pty'); middle(7); over('said-' + w, 60)
def bigrow(s): turn(s, ['BIG 300']); w, t = s.prompt(['WAIT 20']); time.sleep(1); begin(); rig.say(s.id, t); middle(5); over('said-' + w, 60)
def bigask(s): w, t = s.prompt(['WAIT 20']); begin(); rig.say(s.id, 'c' * 300000 + '\n' + t); middle(5); over('said-' + w, 90)
def intnew(s): w, t = s.prompt(['PIECES 60', 'SLOW 20']); rig.say(s.id, t); time.sleep(4); rig.interrupt(s.id); v, u = s.prompt(['WAIT 15']); print('  said:', rig.say(s.id, u)); until(lambda: 'ask-' + v in str(rig.requests()[-1:]), 15, .02); begin(); middle(4); over('said-' + v, 60)
def intnewtyped(s): w, t = s.prompt(['PIECES 60', 'SLOW 20']); rig.say(s.id, t); time.sleep(4); rig.esc(s.id); time.sleep(.3); v, u = s.prompt(['WAIT 15']); types(s, u); until(lambda: 'ask-' + v in str(rig.requests()[-1:]), 15, .02); begin(); middle(4); over('said-' + v, 60)


CASES = {k: v for k, v in list(globals().items()) if callable(v) and getattr(v, '__code__', None) and v.__code__.co_argcount == 1 and v.__code__.co_varnames[:1] == ('s',)}
if case == 'list': rig.close(); shutil.rmtree(rig.root); print(' '.join(CASES)); sys.exit()
try:
    rig.start(); s = S(rig, 'aa', 'pty', **({'skipPermissions': False} if case == 'permission' else {}))
    if case == 'permission': s.id = rig.launch('claude', None, transport='pty', skipPermissions=False); time.sleep(4); rig.watch(s.id); rig.raw(s.id, b'\x1b'); time.sleep(1)     # closes the offer of auto mode
    else: s.begin(); rig.watch(s.id)
    s.turn(); time.sleep(1.2)
    CASES[case](s); time.sleep(1.5); made, bad = rig.made(), rig.rested(a + .5, b - .1) if case != 'quick' else []
    idle = [(round(max(t, a) - rig.began, 1), round(min(e, b) - max(t, a), 2)) for t, e, v in [(x[0], (rig.mine()[i + 1:] + [(b,)])[0][0], x[2]) for i, x in enumerate(rig.mine())] if v.get('status') == 'idle' and min(e, b - .05) - max(t, a + .4) > .02]
    print('  Claude worked from %.1f to %.1f; its own file said idle in that time (at, for): %s' % (a - rig.began, b - rig.began, idle)); print('  states of its file:', sorted({str(v.get('status')) for t, f, v in rig.says if a <= t <= b}))
    wrong = [m for m in made if a <= m[0] and m[0] + 1 < b]
    say_(not wrong, 'no end was made while it worked', wrong); say_(not bad, 'the row works all the time', ['(at, for, mode)', bad])
    rig.story(a - 1); rig.compacts(); say_(rig.until_mode(12, 'input'), 'at its prompt afterwards', rig.row(s.id).get('mode')); rig.arrives(s)
    other = [l for l in set(open(rig.log + '.keys')) if 'OTHER' in l]; say_(not other, 'no other key than the made-up one', other)
finally: finish(rig, ' '.join(x for x in (case, away) if x))
