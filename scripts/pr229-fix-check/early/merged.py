#!/usr/bin/env python3
"""Messages from the app that wait for the end of a working turn, and that Claude may take as one prompt: each arrives once, stands in the chat once,
and nothing says that Claude may not have got it.   merged.py <2|3> [end|kill|agentdies|none] [long] [run]   (what happens right behind their going out)"""
from lib import *
n = int(sys.argv[1]); then = next((x for x in sys.argv[2:] if x.isalpha() and x != 'long'), 'none'); gap = .15 if then != 'none' else 0
rig = ERig('merged-%d-%s-%s%s' % (n, then, 'long' * ('long' in sys.argv), sys.argv[-1]), retries=3); more = ['line %d' % i for i in range(12)] if 'long' in sys.argv else []
try:
    rig.start(); s = S(rig, 'aa', 'pty').begin(); rig.watch(s.id); s.turn(); time.sleep(1); w0, t = s.prompt(['WAIT 6']); rig.say(s.id, t); time.sleep(2); sent = []
    for i in range(n): w, t = s.prompt(more); sent.append((w, t)); print('  told', w, rig.say(s.id, t)); time.sleep(.2)
    until(lambda: any('said-' + w0 in l and '"type":"assistant"' in l for l in rig.last_rows(12)), 20, .01); rig.note('the turn is over')
    if then != 'none':
        until(lambda: any('ask-' + sent[0][0] in str(r['turns'][-1]) for r in rig.requests()), 6, .01); rig.note(then)
        if then == 'kill': rig.kill(); time.sleep(2); rig.start(); rig.note('up')
        elif then == 'end': rig.end(s.id)
        elif then == 'agentdies':
            for p in filter(str.isdigit, os.listdir('/proc')):
                try: a = open('/proc/%s/cmdline' % p, 'rb').read(); e = open('/proc/%s/environ' % p, 'rb').read()
                except OSError: continue
                if s.id.encode() in a and b'wks-shim' not in a and ('HOME=' + rig.home).encode() in e: os.kill(int(p), 9)
    time.sleep(9); rig.story(time.time() - 14)
    chat = rig.chat(s.id); users = [str(x) for k, x in chat if 'user' in k]; notes = [str(x) for k, x in chat if re.search(r'Claude (may not have got|did not get|stopped before)', str(x))]
    rows = [(r['message']['content'] if isinstance(r['message']['content'], str) else '\n'.join(p.get('text') or '' for p in r['message']['content'])) for r in map(json.loads, rig.last_rows(10 ** 6)) if r.get('type') == 'user' and not r.get('isMeta')]
    print('  prompts Claude wrote down:', [x[:120] for x in rows[3:]]); print('  chat:', [x[:120] for x in users[3:]]); print('  notices:', notes)
    for w, t in sent:
        k = 'ask-' + w; got = sum(x.count(k) for x in rows); c = sum(x.count(k) for x in users); note = [x for x in notes if k in x or 'got' in x]
        say_(c == 1, '%s is in the chat once' % w, [c, users[-4:]]); print('    %s: in %d prompts of Claude, %d in the chat, notices %s' % (w, got, c, bool(note)))
        if then in ('none', 'kill'): say_(got == 1, '%s arrived once' % w, [got, rows[-3:]])
        say_(not (got and any(k in x for x in notes)) and not (got == 1 and all('ask-' + v in ''.join(rows) for v, _ in sent) and any('may not have got' in x for x in notes)), '%s: nothing wrong is said of it' % w, notes)
    if then in ('none', 'kill'): rig.arrives(s)
finally: finish(rig, 'merged ' + ' '.join(sys.argv[1:3]))
