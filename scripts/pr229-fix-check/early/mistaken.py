#!/usr/bin/env python3
"""A short message from the app that Claude never took, beside a prompt that is not ours and begins or ends the same: it has to be told, not counted as arrived.
   mistaken.py <case> <claude|engine|both> [tries] [only this try's timing, 0 to 11: e.g. 4]
Cases, ours / the other prompt: okend "ok" / a person's "is that ok"; okstart "y" / "y tho"; same "ok" / a person's "ok"; cronend "ok" / Claude's scheduled "see if all is ok";
shell "ok" / the notice that a shell ended; items: okend while the hub posts boards; two: "ok" and "is that ok", both ours, Claude takes the second only ... or none;
begunwait: Claude stands still the moment our first is marked as begun, the second waits; then it dies;
twoend: "is that ok" taken, then "ok" never. Claude stands still when ours is typed behind the other prompt, so it cannot have read ours when it is killed (claude, both); with
engine it goes on and has to get it, once."""
from lib import *
case, victim = sys.argv[1:3]; tries = int((sys.argv[3:] or ['8'])[0]); rig = ERig('mistaken-%s-%s' % (case, victim), retries=3); flag = rig.root + '/go'; fire = None
OURS, OTHER = {'okend': ('ok', 'is that ok'), 'okstart': ('y', 'y tho'), 'same': ('ok', 'ok'), 'cronend': ('ok', 'see if all is ok'), 'shell': ('ok', None), 'items': ('ok', 'is that ok'), 'two': ('ok', 'is that ok'), 'begunwait': ('first of ours', 'second of ours'), 'twoend': ('ok', 'is that ok')}[case]
def pid():
    for p in filter(str.isdigit, os.listdir('/proc')):
        try: a = open('/proc/%s/cmdline' % p, 'rb').read(); e = open('/proc/%s/environ' % p, 'rb').read()
        except OSError: continue
        if s.id.encode() in a and b'wks-shim' not in a and ('HOME=' + rig.home).encode() in e: return int(p)
def prompts():
    out = []
    for l in rig.last_rows(10 ** 6):
        r = json.loads(l)
        if r.get('type') == 'user' and not r.get('isMeta'): c = r['message']['content']; out.append(c if isinstance(c, str) else '\n'.join(p.get('text') or '' for p in c if isinstance(p, dict)))
    return out
def board(i): rig.http('POST', '/sessions/%s/items' % s.id, {'items': [{'kind': 'board', 'id': 'm%d' % i, 'title': 'ok', 'revision': 1, 'via': 'hub', 'by': {'who': 'agent'}, 'link': {'open': 'board', 'target': 'm%d' % i}}]})
def begun(text, since): return any(e == 'UserPromptSubmit' and text in str(p.get('prompt')) for t, e, p in rig.hooks()[since:])
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); rig.watch(s.id); s.turn(check=False); time.sleep(1); k = 0
    if case == 'cronend': rig.say(s.id, 'CALL CronCreate {"cron": "* * * * *", "prompt": "see if all is ok", "recurring": true}\nSAY made'); rig.has(s.id, 'made', 20)
    for n in [int(sys.argv[4])] * tries if sys.argv[4:] else range(tries):
        h0, chat0, p0 = len(rig.hooks()), len(rig.chat(s.id)), len(prompts()); p = pid(); wait = (0, .01, .03, .06, .1, .2)[n % 6]
        if case == 'shell':
            if os.path.exists(flag): os.remove(flag)
            w, t = s.prompt(['CALL Bash ' + json.dumps({'command': 'while [ ! -e %s ]; do sleep 0.01; done' % flag, 'run_in_background': True})]); rig.say(s.id, t); rig.has(s.id, 'said-' + w, 20); rig.until_mode(10, 'input'); time.sleep(1); h0, chat0, p0 = len(rig.hooks()), len(rig.chat(s.id)), len(prompts()); open(rig.log + '.note', 'w').write('3'); open(flag, 'w').close(); until(lambda: begun('task-notification', h0), 10, .002)
        elif case == 'cronend': until(lambda: rig.row(s.id).get('mode') == 'input', 20); h0, chat0, p0 = len(rig.hooks()), len(rig.chat(s.id)), len(prompts()); until(lambda: begun(OTHER, h0), 75, .002)
        elif case == 'begunwait':
            db = sqlite3.connect('file:%s/data/state.db?mode=ro' % rig.root, uri=True, isolation_level=None); rig.http('POST', '/sessions/%s/message' % s.id, {'text': OURS}); end = time.time() + 5
            while time.time() < end and not db.execute('select 1 from unsent where step = 3').fetchone(): pass
            os.kill(p, 19); db.close(); wait = 0
        elif case in ('two', 'twoend'): rig.say(s.id, OTHER if case == 'twoend' else OURS); case == 'twoend' and until(lambda: begun(OTHER, h0), 5, .001)
        elif n % 2: rig.raw(s.id, OTHER.encode()); time.sleep(.05); rig.raw(s.id, b'\r'); until(lambda: begun(OTHER, h0), 5, .001)
        else:
            os.kill(p, 19); rig.raw(s.id, OTHER.encode()); rig.raw(s.id, b'\r'); time.sleep(.05); rig.http('POST', '/sessions/%s/message' % s.id, {'text': OURS}); time.sleep(.4); os.kill(p, 18); until(lambda: begun(OTHER, h0), 5, .001)
        both = case not in ('shell', 'cronend', 'two', 'twoend', 'begunwait') and n % 2 == 0
        time.sleep(wait); os.kill(p, 19)                       # it stands still: ours is typed, and not read
        both or rig.http('POST', '/sessions/%s/message' % s.id, {'text': OTHER if case in ('two', 'begunwait') else OURS}); step = None
        for i in range(12): case == 'items' and board(100 * n + i); time.sleep(.05)
        try: step = sqlite3.connect('file:%s/data/state.db?mode=ro' % rig.root, uri=True).execute('select step, text from unsent').fetchall()
        except sqlite3.Error as e: step = repr(e)
        if victim in ('claude', 'both'): os.kill(p, 9)
        if victim in ('engine', 'both'): rig.kill(); time.sleep(.5)
        if victim == 'engine': os.kill(p, 18)
        if victim in ('engine', 'both'): rig.start()
        time.sleep(13); new = rig.chat(s.id)[chat0:]; users = [str(x).strip() for k_, x in new if 'user' in k_]; notes = [str(x) for k_, x in new if re.search(r'Claude (may not have got|did not get|stopped before)', str(x))]; took = prompts()[p0:]
        mine = [OURS, OTHER] if case in ('two', 'twoend', 'begunwait') else [OURS]; want = sorted(mine + ([OTHER] if OTHER and case not in ('two', 'twoend', 'begunwait') and any(OTHER == x.strip() or OTHER in x and case != 'same' for x in took + users) else []))
        joined = ''.join(sorted(''.join(users).replace(' ', ''))); right = ''.join(sorted(''.join(want).replace(' ', ''))); own = [u for u in users if not u.startswith('<task')]
        whole = ''.join(sorted(''.join(own).replace(' ', ''))) == right; taken = ''.join(sorted(''.join(x for x in took if '<task' not in x).replace(' ', ''))) == right; ok = whole and (taken or bool(notes)) and not (taken and notes)
        print('%-4s %d +%3d ms: records %s; Claude wrote %s; the chat %s; notices %s' % ('ok' if ok else 'FAIL', n, wait * 1000, step, [x[:40] for x in took], [u[:40] for u in users], notes), flush=True); ok or FAILS.append('%d' % n)
        if rig.row(s.id).get('mode') in ('stopped', None): w, t = s.prompt(); rig.launch('claude', t, resume=s.id, transport='pty'); rig.has(s.id, 'said-' + w, 25)
        until(lambda: rig.row(s.id).get('mode') == 'input', 20); time.sleep(1)
        if case == 'cronend' and n < tries - 1 and victim != 'engine': time.sleep(1)
finally: finish(rig, 'mistaken ' + ' '.join(sys.argv[1:3]))
