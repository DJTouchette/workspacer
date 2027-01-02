#!/usr/bin/env python3
"""Texts that Claude's terminal may change: each sent from the app to a terminal at rest, answered, then kill -9 and a start. It has to be in the chat once, and
nothing may say that it is missing if Claude has it.   changed.py <group 0-5, or names with commas> [end|nokill]     Prints for each: what was sent, Claude's row, what the chat added."""
from lib import *
T = [('bang', '!echo from-the-shell'), ('bang-space', '! is a sign'), ('hash', '# remember this'), ('hash-word', '#hashtag first'), ('at', '@README.md what is in it'), ('at-none', '@no/such/file.md what is it'), ('question', '?'), ('question-word', '? what now'),
     ('no-command', '/nosuchcommand'), ('no-command-args', '/nosuchcommand with words'), ('slash-word', '/ word'), ('slash', '/'), ('path', '/home/x y'), ('path-file', '/etc/hosts is a file'), ('cost', '/cost'), ('backslash-end', 'ends with a backslash \\'), ('backslash-two', 'ends with two \\\\'), ('backslash-mid', 'C:\\new\\table and \\n \\t'), ('backslash-line', 'first \\\nsecond'),
     ('reminder', 'before <system-reminder>mine</system-reminder> after'), ('reminder-only', '<system-reminder>only mine</system-reminder>'), ('command-name', 'see <command-name>/x</command-name> here'), ('command-only', '<command-name>/x</command-name>'), ('stdout', '<local-command-stdout>mine</local-command-stdout>'), ('bash-input', '<bash-input>ls</bash-input>'), ('html', 'make this <b>bold</b> &amp; &lt;i&gt;'), ('notification', '<task-notification>mine</task-notification>'), ('interrupted', '[Request interrupted by user]'), ('caveat', '<local-command-caveat>mine</local-command-caveat> x'),
     ('pasted', 'own <pasted_content id="ab12">\nmine\n</pasted_content id="ab12"> end'), ('pasted-only', '<pasted_content id="ab12">\nmine\n</pasted_content id="ab12">'), ('pasted-open', 'an open <pasted_content id="ab12"> tag'), ('pasted-long', 'own <pasted_content id="ab12">\n' + '\n'.join('mine %d' % i for i in range(12)) + '\n</pasted_content id="ab12"> end'), ('image-tag', 'see [Image #1] and [Pasted text #1 +3 lines]'),
     ('control', 'bell\x07 and \x01 and \x0b and \x0c and \x7f end'), ('escape', 'an \x1b[31mred\x1b[0m word'), ('crlf', 'one\r\ntwo\r\nthree'), ('cr', 'one\rtwo'), ('zero-width', 'zero\u200bwidth\u200d and \ufeffbom \u2060x'), ('decomposed', 'a\u0308 o\u0308 u\u0308 e\u0301'), ('composed-mix', '\u00e4 a\u0308 \u212b \ufb01'), ('bidi', 'x \u202eabc\u202c y \u2066z\u2069'), ('nbsp', 'a\u00a0b\u2003c\u3000d'), ('trailing', 'one   \ntwo   \nthree   '), ('blank20', 'one' + '\n' * 21 + 'two'), ('tabs', 'a\tb\t\tc\n\tindented'), ('tag-chars', 'flag \U0001f3f4\U000e0067\U000e0062\U000e0065\U000e006e\U000e0067\U000e007f x'), ('private', 'x \ue000 \uf8ff y'),
     ('image', 'PROJECT/pic.png'), ('image-words', 'look at PROJECT/pic.png please'), ('image-quoted', "'PROJECT/pic.png'"), ('file-path', 'PROJECT/README.md'), ('ultrathink', 'ultrathink about it'), ('ultracode', 'ultracode'), ('kb30', 'K' + 'thirty kilobytes of it, ' * 1250), ('kb30-lines', '\n'.join('line %d of thirty kilobytes' % i for i in range(1100))), ('kb300', 'M' + 'three hundred of them, ' * 13000), ('dot', '.'), ('emoji', '\U0001f600'), ('emoji-family', '\U0001f468\u200d\U0001f469\u200d\U0001f467 x'), ('space', 'two  spaces   here'), ('exit', 'exit'), ('quit', 'quit'), ('number', '1'), ('yes', 'y')]
pick = sys.argv[1].split(',') if not sys.argv[1].isdigit() else None; group = 0 if pick else int(sys.argv[1]); nokill = 'nokill' in sys.argv; end = 'end' in sys.argv; rig = ERig('changed-%s%s%s' % (len(pick) if pick else group, '-pick' * bool(pick), '-nokill' * nokill + '-end' * end), retries=3); cut = lambda x: (repr(x) if len(repr(x)) < 420 else repr(x)[:200] + ' ... ' + repr(x)[-160:] + ' (%d characters)' % len(str(x)))
def content(r): c = (r.get('message') or {}).get('content', r.get('content')); return c if isinstance(c, str) else '\n'.join(p.get('text') or '[%s]' % p.get('type') for p in c or [] if isinstance(p, dict))
def rows(): return [json.loads(l) for l in rig.last_rows(10 ** 6) if l.strip().startswith('{')]
def kinds(): return [(k, str(x)) for k, x in [(i['kind'], i.get('text') or i.get('name') or i.get('output') or i.get('content') or '') for i in rig.items(s.id)]]
plain = lambda t: ''.join(c for c in t if not c.isspace() and c.isprintable())
try:
    rig.start(); open(rig.project + '/pic.png', 'wb').write(base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg=='))
    s = S(rig, 'aa', 'pty').begin(); rig.watch(s.id); time.sleep(1)
    for name, text in ([x for x in T if x[0] in pick] if pick else T[group::6]):
        text = text.replace('PROJECT', rig.project); nr, nc, nq = len(rows()), len(kinds()), len(rig.requests())
        try: told = rig.say(s.id, text)
        except Refused as e: print('refused %s: %s' % (name, str(e)[:200])); continue
        until(lambda: len(rig.requests()) > nq or any(r.get('type') in ('user', 'system') for r in rows()[nr:]), 8, .01); time.sleep(.12)
        if end: rig.end(s.id)
        elif not nokill: rig.kill(); time.sleep(.8); rig.start()
        time.sleep(40 if pick else 7); new = kinds()[nc:]; notes = [x for k, x in new if re.search(r'(may not have got|did not get|stopped before)', x)]; users = [(k, x) for k, x in new if 'user' in k or k in ('slash_command', 'bash_input', 'bash')]
        wrote = [(r['type'], content(r)) for r in rows()[nr:] if r.get('type') in ('user', 'system') and not r.get('isMeta') and content(r)]; model = [t for r in rig.requests()[nq:] if r['tools'] for role, t in r['turns'][-1:]]
        arrived = bool(model) or any(t == 'user' for t, _ in wrote); ok = len(users) == 1 and not (notes and arrived) and (arrived or notes)
        print('%-4s %-16s sent %s' % ('ok' if ok else 'FAIL', name, cut(text)), flush=True)
        if pick or not ok or plain(users[0][1]) != plain(text): print('          row  %s\n          chat %s\n          said %s; model got %d; row mode %s, own %s, screen ends %s' % ([(t, cut(x)) for t, x in wrote][:4], [(k, cut(x)) for k, x in new if 'assistant' not in k][:5], notes, len(model), rig.row(s.id).get('mode'), rig.own(), cut(re.sub(r'\s+', ' ', re.sub(r'\x1b\[\d*C', ' ', re.sub(r'\x1b\[[0-9;?]*[A-BD-Za-z]|\x1b\][^\x07]*\x07', '', json.loads(rig.screen(10 ** 7)).get('text', '') if rig.screen(10 ** 7).startswith('{') else '')))[-400:])))
        if not ok: FAILS.append(name)
        # Whatever stands open or in the line goes: Esc twice would open a list, so Ctrl+U, and a resume if it is gone.
        if rig.row(s.id).get('mode') in ('stopped', None): w, t = s.prompt(); rig.launch('claude', t, resume=s.id, transport='pty'); rig.has(s.id, 'said-' + w, 25); time.sleep(1)
        else:
            if rig.own() == 'waiting': rig.esc(s.id); time.sleep(.6)
            rig.raw(s.id, b'\x15' * 20); time.sleep(.5); w, t = s.prompt(); rig.say(s.id, t); got = rig.has(s.id, 'said-' + w, 15)
            if not got: print('          the next message did not arrive; screen', repr(rig.screen(300))); FAILS.append(name + ': the next one'); rig.end(s.id); time.sleep(1); rig.launch('claude', 'SAY back', resume=s.id, transport='pty'); time.sleep(5)
            late = [(k, cut(x)) for k, x in kinds()[nc + len(new):] if 'user' in k and plain(x) == plain(text)]
            if late: print('          LATER in the chat again', late); FAILS.append(name + ': again')
        time.sleep(.8)
finally: finish(rig, 'changed ' + ' '.join(sys.argv[1:]))
