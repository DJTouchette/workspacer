#!/usr/bin/env python3
"""Ctrl+U many times in one write, then the next message at once; how a put-back message looks by its size; stashes.   clear.py <case>"""
from term import *
case, _, arg = sys.argv[1].partition('/'); t = T('clear-' + sys.argv[1].replace('/', '-'))
def rows(): return [json.loads(l) for f in glob.glob(t.home + '/.claude/projects/*/*.jsonl') for l in open(f)]
def busy(): t.wait(lambda: t.status() == 'busy', 8); time.sleep(1.2)
def got(n, word): t.wait(lambda: any(word in a for a in t.asked()[n:]), 10); return [a[-160:] for a in t.asked()[n:] if word in a]
try:
    print('== ' + sys.argv[1]); t.turn('one')
    if case == 'lines':      # a message of so many lines, interrupted, cleared and the next one in the same breath
        k = int(arg); text = 'WAIT 15\nSAY said-old' + ''.join('\nline %d %s' % (i, 'x' * 20) for i in range(k - 2)); t.send(text); busy(); n = len(t.asked()); t0 = time.time(); t.key('esc', gap=0); t.wait(lambda: t.status() == 'idle', 5); print('   idle %.2f s after esc; composer then %s' % (time.time() - t0, t.composer()[:2]))
        time.sleep(1); c = t.composer(); print('   put back as %d rows: %s ... %s' % (len(c), c[:2], c[-1:])); os.write(t.fd, b'\x15' * (2 * k + 20)); os.write(t.fd, PASTE('SAY marker')); time.sleep(.15); os.write(t.fd, b'\r'); print('   the model got %r' % got(n, 'marker'))
    if case == 'race':       # the keys right behind Esc, without waiting for the put-back
        for gap in (0, .02, .05, .1, .3):
            t.send('SAY said-old\nWAIT 15'); busy(); n = len(t.asked()); os.write(t.fd, b'\x1b'); time.sleep(.08); t.wait(lambda: t.status() == 'idle', 5); time.sleep(gap); os.write(t.fd, b'\x15' * 30); os.write(t.fd, PASTE('SAY marker%d' % (gap * 100))); time.sleep(.15); os.write(t.fd, b'\r'); print('   %.2f s behind idle: the model got %r' % (gap, got(n, 'marker%d' % (gap * 100)))); t.wait(lambda: t.status() == 'idle', 20); time.sleep(1)
    if case == 'compact':
        t.turn('two'); json.dump({'wait': 15}, open(t.log + '.compact', 'w')); t.send('/compact focus on the words'); busy(); t.key('esc'); time.sleep(1.5); t.show('canceled'); n = len(t.asked()); os.write(t.fd, b'\x15' * 30); time.sleep(.4); t.show('ctrl-u'); t.paste('SAY marker'); t.key('enter'); print('   the model got %r' % got(n, 'marker'))
    if case == 'compactrows':
        t.turn('two'); json.dump({'wait': 15}, open(t.log + '.compact', 'w')); t.send('/compact'); busy(); t.key('my own draft'); n = len(rows()); t.key('esc'); time.sleep(1.5); [print('   row', json.dumps(r)[:900]) for r in rows()[n:]]
    if case == 'stashes':
        t.key('draft A'); t.key('ctrl-s'); time.sleep(.4); t.key('draft B'); t.key('ctrl-s'); time.sleep(.4); t.show('A stashed, B stashed over it'); n = len(t.asked()); t.send('SAY marker'); got(n, 'marker'); t.wait(lambda: t.status() == 'idle', 9); time.sleep(.7); t.show('after a message'); t.key('ctrl-u'); time.sleep(.3); t.key('ctrl-s'); time.sleep(.4); t.show('cleared, ctrl-s: is A still there?')
    if case == 'puttwice':   # interrupted, cleared, then up: the old words are not lost
        t.send('SAY said-old\nWAIT 15'); busy(); t.key('esc'); time.sleep(1); os.write(t.fd, b'\x15' * 30); time.sleep(.4); t.show('cleared'); t.key('up'); time.sleep(.4); t.show('up'); print('   user rows', [str(r['message']['content'])[:60] for r in rows() if r.get('type') == 'user'])
    if case == 'editback':   # what a person adds to the put-back text
        t.send('SAY said-old\nWAIT 15'); busy(); t.key('esc'); time.sleep(1); t.key(' and mine'); t.show('a person goes on typing'); t.key('ctrl-s'); time.sleep(.4); n = len(t.asked()); t.send('SAY marker'); print('   the model got %r' % got(n, 'marker')); t.wait(lambda: t.status() == 'idle', 9); time.sleep(.7); t.show('ctrl-s, a message, then')
    if case == 'narrow': print('   ', t.composer()); t.send('WAIT 15\nSAY said-old ' + 'long words in one line ' * 20); busy(); t.key('esc'); time.sleep(1); t.show('put back, wrapped')
finally: t.close()
