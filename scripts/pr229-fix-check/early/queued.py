#!/usr/bin/env python3
"""Messages from the app that wait for the end of a working turn and go out together: each stands in the chat once, whole and as it was sent, arrived or is
said to be missing, and nothing false is said.   queued.py <texts> <then> [run]
texts: short2 short3 long2 long3 mixed (long, short, long) equal ("go on" twice) equal3 start (the 2nd is the beginning of the 1st) tail (of its end) starts
(the 1st is the beginning of the 2nd) tags (a person wrote <pasted_content> in it) tagslong blank (blank lines around) signs signs2 emoji dots numbers (differ in little) one onelong
then: none; kill (-9, when the model has the prompt) killnow (right behind the last 200) update; end endnow; agentdies (Claude -9, when the model has it) agentwrote
(when it wrote the prompt down)"""
from lib import *
import itertools
kind, then = sys.argv[1:3]; rig = ERig('queued-%s-%s-%s' % (kind, then, (sys.argv[3:] or ['1'])[0]), retries=3)
long = lambda k: 'long %s begins\n' % k + '\n'.join('line %d of %s' % (i, k) for i in range(11)) + '\nend of %s' % k
own = 'look at <pasted_content id="ab12">\nthis is mine\n</pasted_content id="ab12"> please'
TEXTS = {'short2': ['first thing', 'second thing'], 'short3': ['first thing', 'second thing', 'third thing'], 'long2': [long('A'), long('B')], 'long3': [long('A'), long('B'), long('C')], 'mixed': [long('A'), 'a short one', long('B')],
         'equal': ['go on', 'go on'], 'equal3': ['go on', 'go on', 'go on'], 'start': ['mend the fence and the gate', 'mend the fence'], 'tail': ['mend the fence and the gate', 'the gate'], 'starts': ['mend the fence', 'mend the fence and the gate'],
         'tags': [own, 'and this'], 'tagslong': ['\n\n<pasted_content id="ab12">\nall mine\n</pasted_content id="ab12">\n', own + '\n' + long('A')], 'blank': ['\n\n  blank around  \n\n', 'x\n\n\ny\n'], 'one': ['only this'], 'signs': ['yes', 'yes?'], 'signs2': ['yes?', 'yes'], 'emoji': ['\U0001f600', '\U0001f680'], 'dots': ['.', '...'], 'numbers': ['1', '1'], 'ok': ['ok', 'ok.'], 'eight': ['thing %s' % c for c in 'abcdefgh'][:5], 'onelong': [long('A')]}[kind]
plain = lambda t: re.sub(r'\s+', '', t)
def unwrap(t):                                               # what Claude itself puts around a paste; one that stands in a message of ours is not taken off
    out = re.sub(r'(?:\n\n)?<pasted_content id="([0-9a-f]{4})">\n(.*?)\n</pasted_content id="\1">\n?', lambda m: m[0] if m[1] == 'ab12' else m[2], t, flags=re.S); return out
def splits(texts):
    """Which messages make up `texts` together, each once at most; None if there is something else or more."""
    whole = plain(''.join(texts))
    for n in range(len(TEXTS), -1, -1):
        for p in itertools.permutations(range(len(TEXTS)), n):
            if plain(''.join(TEXTS[i] for i in p)) == whole: return list(p)
def content(r): c = r['message']['content']; return c if isinstance(c, str) else '\n'.join(p.get('text') or '' for p in c if isinstance(p, dict))
def prompts():
    out = []
    for l in rig.last_rows(10 ** 6):
        try: r = json.loads(l)
        except ValueError: continue
        if r.get('type') == 'user' and not r.get('isMeta') and not (isinstance(r['message']['content'], list) and any(p.get('type') == 'tool_result' for p in r['message']['content'])): out.append(content(r))
    return out
def look(when, sure=True):
    at = lambda xs: next((i for i, x in enumerate(xs) if 'ask-aa-03x' in x), -1) + 1; after = lambda xs: [x for x in xs[at(xs):] if 'ask-aa-0' not in x and not x.startswith('[Request interrupted')]
    chat = rig.chat(s.id); users = after([str(x) for k, x in chat if 'user' in k]); notes = [str(x) for k, x in chat if re.search(r'(Claude|agent) (may not have got|did not get|stopped before)', str(x))]; told = after(prompts())
    got = splits([unwrap(t) for t in told]); shown = splits([unwrap(x) for x in users]); n = len(TEXTS); missing = n - len(got or [])
    say_(got is not None, when + ': Claude got none twice', [t[:200] for t in told]); say_(shown is not None and (len(shown) == n or not sure and len(shown) >= 1), when + ': each is in the chat once', ['parts %s' % shown] + [x[:200] for x in users])
    if any('pasted_content' in x for x in users) and 'tags' not in kind: print('     later list: tag lines are shown', when)
    if 'tags' in kind: say_(all(any(plain(t) in plain(x) for x in users) for t in TEXTS), when + ': the tags a person wrote stay', users)
    wrong = notes and not missing; say_(not wrong, when + ': nothing false is said', [notes, 'arrived %s' % got]); missing and sure and say_(bool(notes), when + ': that some did not arrive is said', ['arrived %s of %d' % (got, n), rig.row(s.id).get('mode')])
    print('     %s: Claude wrote %d prompts with %s; the chat has %d items with %s; notices %s; row %s' % (when, len(told), got, len(users), shown, notes, rig.row(s.id).get('mode')))
def die():
    for p in filter(str.isdigit, os.listdir('/proc')):
        try: a = open('/proc/%s/cmdline' % p, 'rb').read(); e = open('/proc/%s/environ' % p, 'rb').read()
        except OSError: continue
        if s.id.encode() in a and b'wks-shim' not in a and ('HOME=' + rig.home).encode() in e: os.kill(int(p), 9)
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); rig.watch(s.id); s.turn(); time.sleep(1); w0, t = s.prompt(['WAIT 5']); rig.say(s.id, t); time.sleep(1.5)
    for t in TEXTS: r = rig.say(s.id, t); r.get('ok') or print('told', r)
    first = plain(TEXTS[0])[:10]
    if then in ('killnow', 'endnow'): pass
    elif then == 'agentwrote': until(lambda: any(first in plain(p) for p in prompts()[3:]), 20, .004)
    elif then != 'none': until(lambda: first in plain(str(rig.requests()[-1]['turns'][-1:])), 20, .01)
    rig.note(then)
    if then in ('kill', 'killnow'): rig.kill(); time.sleep(1.5); rig.start()
    elif then == 'update': rig.down('update', 1.5)
    elif then in ('end', 'endnow'): rig.end(s.id)
    elif then.startswith('agent'): die()
    time.sleep(13 if then == 'killnow' else 9); look('at once', then not in ('none',)); rig.restart(hard=False); time.sleep(4); look('after a restart')
    if rig.row(s.id).get('mode') in ('stopped', None): w, t = s.prompt(); rig.launch('claude', t, resume=s.id, transport='pty'); rig.has(s.id, 'said-' + w, 30); time.sleep(3)
    else: w, t = s.prompt(); rig.say(s.id, t); ok = rig.has(s.id, 'said-' + w, 25); say_(ok, 'the next message arrives', rig.row(s.id).get('mode')); time.sleep(3)
    look('a message later')
    if FAILS: rig.story(time.time() - 60)
finally: finish(rig, 'queued ' + ' '.join(sys.argv[1:3]))
