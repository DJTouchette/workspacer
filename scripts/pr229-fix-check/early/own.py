#!/usr/bin/env python3
"""A message typed by the engine while Claude begins with something else, and Claude (or the engine, or both) is killed: it is at Claude and in the chat once, or in
the chat with the notice. Never gone with nobody told.   own.py <what> <claude|engine|both> [times]
what: shellstop, agentstop, cronstop (as shell, agent, cron, but Claude stands still while both come), shell, agent (one in the background ends), cron (a prompt Claude gives itself each minute), stophook (the user's hook sends Claude on), autocompact, compact,
refuse, refuseperson, refuseapp, refusecron (the user's hook erases our message; then nothing, a person's prompt, one from the app, a scheduled one), person, personfirst (a person's prompt
just behind, just before), clear, resume (a person types that just before), person2 (a person's prompt some seconds later, Claude lives on), two (terminals in one folder)"""
from lib import *
what, victim = sys.argv[1:3]; still = what.endswith('stop'); what = what[:-4] if still else what; times = int((sys.argv[3:] or ['10'])[0]); R_ = random.Random(what + victim); HOOK = {}
if what.startswith('refuse'): HOOK = {'hooks': {'UserPromptSubmit': [{'hooks': [{'type': 'command', 'command': 'grep -q REFUSE && { echo not-that >&2; exit 2; }; exit 0'}]}]}}
rig = ERig('own-%s%s-%s-%d' % (what, '-still' * still, victim, os.getpid()), retries=3, settings=HOOK or None); flag = rig.root + '/go'
if what == 'stophook': p = rig.home + '/.claude/settings.json'; c = json.load(open(p)); c['hooks'] = {'Stop': [{'hooks': [{'type': 'command', 'command': '[ -e %s ] && { rm %s; echo \'{"decision":"block","reason":"go on\\nWAIT 3\\nSAY went-on"}\'; }; exit 0' % (flag, flag)}]}]}; json.dump(c, open(p, 'w'))


def pid(x):
    for p in filter(str.isdigit, os.listdir('/proc')):
        try: a = open('/proc/%s/cmdline' % p, 'rb').read(); e = open('/proc/%s/environ' % p, 'rb').read()
        except OSError: continue
        if x.id.encode() in a and b'wks-shim' not in a and ('HOME=' + rig.home).encode() in e: return int(p)
def files():
    out = []
    for f in glob.glob(rig.home + '/.claude/projects/*/*.jsonl'):
        for l in open(f):
            try: r = json.loads(l)
            except ValueError: continue
            if r.get('type') in ('user', 'queue-operation') or r.get('type') == 'attachment': out.append((r['type'], json.dumps(r.get('message') or r.get('content') or r.get('attachment'))))
    return out
def typed(x, t): rig.raw(x.id, t.encode()); time.sleep(.06); rig.raw(x.id, b'\r')
def asked(text, since): return [r for r in rig.requests()[since:] if r['tools'] and any(role == 'user' and text in x for role, x in r['turns'][-6:])]
def alive(x):
    if rig.row(x.id).get('mode') in ('stopped', None): w, t = x.prompt(); rig.launch('claude', t, resume=x.id, transport='pty'); rig.has(x.id, 'said-' + w, 25)
    until(lambda: rig.row(x.id).get('mode') == 'input', 25); time.sleep(.6)
fire = None


def once(n, gap):
    """Brings Claude to its own beginning, sends ours, kills; returns our text."""
    global fire
    word = 'ours-%02d-%s' % (n, what); text = word + '\nSAY said-' + word; since = len(rig.requests()); off = (n % 5 - 1) * .03
    if os.path.exists(flag): os.remove(flag)
    if what in ('shell', 'agent'):
        cmd = 'while [ ! -e %s ]; do sleep 0.01; done' % flag; w, t = s.prompt(['CALL Bash ' + json.dumps({'command': cmd, 'run_in_background': True}) if what == 'shell' else 'CALL Agent ' + json.dumps({'description': 'kid', 'prompt': 'TOOL ' + cmd + '\nSAY kid-done', 'subagent_type': 'general-purpose', 'run_in_background': True})])
        rig.say(s.id, t); until(lambda: rig.has(s.id, 'said-' + w, 20), 20); time.sleep(1.5); open(rig.log + '.note', 'w').write('2'); p = pid(s); now = lambda: open(flag, 'w').close()
    elif what in ('cron', 'refusecron') and fire is None:
        rig.say(s.id, 'CALL CronCreate {"cron": "* * * * *", "prompt": "the scheduled thing\\nWAIT 2\\nSAY scheduled-done", "recurring": true}\nSAY made'); rig.has(s.id, 'made', 20); until(lambda: asked('the scheduled thing', 0), 140, .01); r = asked('the scheduled thing', 0); fire = r[0]['t'] % 60 if r else 'none'; print('  a scheduled prompt begins %s s into the minute' % fire); time.sleep(4)
    elif what == 'autocompact': w, t = s.prompt(['USED 990000']); rig.compacts(wait=3); rig.say(s.id, t); rig.has(s.id, 'said-' + w, 20); time.sleep(1)
    if still and what != 'cron':
        os.kill(p, 19)
        if n % 2: rig.say(s.id, text); time.sleep(.05); now()
        else: now(); time.sleep(.05); rig.say(s.id, text)
        time.sleep(.3); os.kill(p, 18)
    elif what in ('shell', 'agent'):
        if off < 0: rig.say(s.id, text); time.sleep(-off); now()
        else: now(); time.sleep(off + .05 * (n % 3)); rig.say(s.id, text)
    elif what == 'cron':
        alive(s); p = pid(s); at = time.time(); nxt = (at // 60) * 60 + fire; nxt += 60 * (nxt < at + 2); time.sleep(nxt - (.5 if still else .12) + (0 if still else off) - time.time()); still and os.kill(p, 19); rig.say(s.id, text)
        if still: time.sleep(max(0, nxt + .2 + .1 * (n % 3) - time.time())); os.kill(p, 18)
    elif what == 'stophook': w, t = s.prompt(['WAIT 2']); p = pid(s); open(flag, 'w').close(); rig.say(s.id, t); time.sleep(1); rig.say(s.id, text); until(lambda: any('said-' + w in str(r['answer'].get('text')) for r in rig.requests()), 10, .01); time.sleep(2.0)
    elif what == 'autocompact': p = pid(s); rig.say(s.id, text); time.sleep(.5 * (n % 4))
    elif what == 'compact': p = pid(s); rig.compacts(wait=3); rig.say(s.id, '/compact'); time.sleep(.03 * (n % 6)); rig.say(s.id, text)
    elif what.startswith('refuse'): text = 'REFUSE ' + text; p = pid(s); rig.say(s.id, text); time.sleep(1.5)
    elif what in ('person', 'person2'): p = pid(s); rig.say(s.id, text); time.sleep((n % 5) * .01 if what == 'person' else 3); typed(s, 'a person says %02d' % n)
    elif what == 'personfirst': p = pid(s); typed(s, 'a person says %02d' % n); time.sleep((n % 5) * .01); rig.say(s.id, text)
    elif what in ('clear', 'resume'): p = pid(s); typed(s, '/clear' if what == 'clear' else '/resume ' + other.id); time.sleep((n % 6) * .05); rig.say(s.id, text)
    elif what == 'two': p = pid(s); rig.say(other.id, 'the other one %02d\nSAY x' % n); rig.say(s.id, text)
    if what == 'refuseperson': typed(s, 'a person says %02d' % n); time.sleep(2)
    if what == 'refuseapp': rig.say(s.id, 'another from the app %02d\nSAY x' % n); time.sleep(2)
    if what == 'refusecron': at = time.time(); nxt = (at // 60) * 60 + fire; time.sleep(nxt + 60 * (nxt < at) + 3 - at)
    time.sleep(gap)
    if what != 'person2':
        if victim in ('claude', 'both') and p: 
            try: os.kill(p, 9)
            except OSError: print('   claude is gone already')
        if victim in ('engine', 'both'): rig.kill(); time.sleep(.5); rig.start()
    return word, text


try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); other = S(rig, 'bb', 'pty').begin() if what in ('two', 'resume') else None; rig.watch(s.id); s.turn(check=False); time.sleep(1); tally = {}
    for n in range(times):
        gap = (0, .01, .03, .06, .1, .15, .2, .3, .5, 1.2)[n % 10]; chat0 = len(rig.chat(s.id)); hooks0 = len(rig.hooks()); word, text = once(n, gap); time.sleep(13 if victim != 'claude' else 8)
        rows = files(); got = sum(t == 'user' and word in x for t, x in rows); model = len([1 for r in rig.requests() if r['tools'] and any(role == 'user' and word in x for role, x in r['turns'][-1:])])
        chats = [(k, str(x)) for y in {s.id} | ({other.id} if other else set()) for k, x in rig.chat(y)]; shown = sum(word in x for k, x in chats if 'user' in k); notes = [str(x) for k, x in rig.chat(s.id)[chat0:] if re.search(r'Claude (may not have got|did not get|stopped before)', str(x))]
        # what the next turn brings may still show it
        ok = shown == 1 and (got == 1 or bool(notes)) and not (got == 1 and notes) or what.startswith('refuse') and shown == 1 and bool(notes)
        begun = [str(p.get('prompt'))[:30] for t, e, p in rig.hooks()[hooks0:] if e == 'UserPromptSubmit']; k = 'chat %d, rows %d, model %d, notice %s' % (shown, got, model, bool(notes)); tally[k] = tally.get(k, 0) + 1
        print('%-4s %2d +%3d ms: %s; hooks %s; notices %s; row %s' % ('ok' if ok else 'FAIL', n, gap * 1000, k, begun, notes, rig.row(s.id).get('mode')), flush=True)
        if not ok: FAILS.append('%d: %s' % (n, k)); print('       chat since:', [(k_, x[:70]) for k_, x in rig.chat(s.id)[chat0:]][:9])
        if n < times - 1: alive(s); late = sum(word in str(x) for k_, x in rig.chat(s.id) if 'user' in k_); late == shown or print('       later: in the chat %d times' % late)
    print('  ', tally)
finally: finish(rig, 'own ' + ' '.join(sys.argv[1:3]))
