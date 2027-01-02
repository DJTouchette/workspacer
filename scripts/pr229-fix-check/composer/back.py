#!/usr/bin/env python3
"""What the composer holds after an interrupt, and what the keys do with it.   back.py <case>"""
from term import *
case, _, how = sys.argv[1].partition('/'); t = T('back-' + sys.argv[1].replace('/', '-'))
def stop_(): t.key({'': 'esc', 'esc': 'esc', 'ctrl-c': 'ctrl-c'}.get(how, 'esc')) if how != 'sigint' else os.kill(t.pid, signal.SIGINT); time.sleep(2)
def rows(): return [json.loads(l) for f in glob.glob(t.home + '/.claude/projects/*/*.jsonl') for l in open(f)]
def busy(): t.wait(lambda: t.status() == 'busy', 8); time.sleep(1.5)
def after(word='marker'):
    n = len(t.asked()); t.paste('SAY ' + word); t.show('typed a message behind it'); t.key('enter'); t.wait(lambda: len(t.asked()) > n, 8); t.wait(lambda: t.status() == 'idle', 8); time.sleep(.7); print('   the model got: %r' % [a[-200:] for a in t.asked()[n:]]); t.show('after that')
try:
    print('== ' + sys.argv[1]); t.turn('one'); t.show('at the prompt')
    M = 'SAY said-old\nWAIT 15'
    if case == 'sent': t.send(M); busy(); t.show('sent, no word yet'); stop_(); t.show('interrupted'); after()
    if case == 'draft': t.send(M); busy(); t.key('my own draft'); t.show('a draft typed meanwhile'); stop_(); t.show('interrupted'); after()
    if case == 'draft2': t.send(M); busy(); t.paste('draft a\ndraft b'); stop_(); t.show('interrupted'); stop_(); t.show('interrupted again')
    if case == 'long': t.send('SAY said-old\nWAIT 15\n' + '\n'.join('line %d of a long message' % i for i in range(40))); busy(); stop_(); t.show('interrupted'); t.key(*['ctrl-u'] * 6, gap=.05); t.show('6 times ctrl-u'); t.key('ctrl-c'); time.sleep(.5); t.show('ctrl-c'); after()
    if case == 'text': t.send('SLOW 15\nSAY ' + ' '.join('w%d' % i for i in range(60))); busy(); time.sleep(2); stop_(); t.show('interrupted in the text'); after()
    if case == 'tool': t.send('TOOL sleep 15\nSAY said-old'); busy(); time.sleep(2); stop_(); t.show('interrupted in a tool'); after()
    if case == 'textdraft': t.send('SLOW 15\nSAY ' + ' '.join('w%d' % i for i in range(60))); busy(); t.key('my own draft'); time.sleep(2); stop_(); t.show('interrupted in the text'); after()
    if case == 'queued': t.send('TOOL sleep 15\nSAY said-old'); busy(); t.send('SAY queued-one'); time.sleep(.5); t.send('SAY queued-two'); time.sleep(.5); t.show('two messages wait in Claude'); stop_(); t.show('interrupted'); time.sleep(3); t.show('3 s later'); print('   the model got: %r' % [a[-120:] for a in t.asked()[-3:]])
    if case == 'queueddraft': t.send('TOOL sleep 15\nSAY said-old'); busy(); t.send('SAY queued-one'); time.sleep(.5); t.key('my own draft'); stop_(); t.show('interrupted'); time.sleep(3); t.show('3 s later'); print('   the model got: %r' % [a[-120:] for a in t.asked()[-3:]])
    if case == 'queuedfirst': t.send(M); busy(); t.send('SAY queued-one'); time.sleep(.5); stop_(); t.show('interrupted'); time.sleep(3); t.show('3 s later'); print('   the model got: %r' % [a[-120:] for a in t.asked()[-3:]])
    if case.startswith('compact'):
        t.turn('two'); json.dump({'wait': 15}, open(t.log + '.compact', 'w')); t.key('/compact'); time.sleep(.5); t.key('enter'); busy(); t.show('/compact works')
        if case == 'compactdraft': t.key('my own draft'); t.show('a draft typed meanwhile')
        if case == 'compactwords': pass
        n = len(rows()); stop_(); t.show('canceled'); print('   new rows of the transcript: %s' % [(r.get('type'), str(r)[:160]) for r in rows()[n:]]); json.dump({}, open(t.log + '.compact', 'w'))
        if case == 'compactclear': t.key('ctrl-c'); time.sleep(.5); t.show('ctrl-c'); print('   ', t.foot()); after()
    if case == 'stash':
        t.key('my own draft'); t.show('a draft'); t.key('ctrl-s'); time.sleep(.5); t.show('ctrl-s'); print('   ', [l for l in t.lines() if 'tash' in l]); t.key('ctrl-s'); time.sleep(.5); t.show('ctrl-s again'); t.key('ctrl-s'); time.sleep(.5); after()
        t.key('ctrl-s'); time.sleep(.4); t.key('second draft'); t.key('ctrl-s'); time.sleep(.5); t.show('another draft over a stashed one, ctrl-s'); t.key('ctrl-s'); time.sleep(.5); t.show('ctrl-s'); 
    if case == 'stashbusy': t.send(M); busy(); t.key('my own draft'); t.key('ctrl-s'); time.sleep(.5); t.show('stashed in a turn'); t.wait(lambda: t.status() == 'idle', 20); time.sleep(1); t.show('the turn is over'); after()
    if case == 'stashcmd': t.key('my own draft'); t.key('ctrl-s'); time.sleep(.5); t.paste('/cost'); t.key('enter'); time.sleep(2); t.show('after /cost'); t.key('esc'); time.sleep(.5); t.show('after esc')
    if case == 'twice':     # does a second ctrl-c right behind the first end Claude?
        for gap in (.02, .3, 1.0):
            t.key('hello there'); t.key('ctrl-c', gap=gap); t.show('ctrl-c, %.2f s' % gap); t.key('ctrl-c'); time.sleep(.5); gone = os.waitpid(t.pid, os.WNOHANG)[0]; print('   second ctrl-c after %.2f s: %s, foot %s' % (gap, 'CLAUDE IS GONE' if gone else 'alive', t.foot()[:2]))
            if gone: break
            time.sleep(3)
    if case == 'busyempty': # a race: the turn began just before the key
        t.send(M); time.sleep(.3); t.key('ctrl-c'); time.sleep(1.5); t.show('ctrl-c 0.3 s behind a message')
    if case == 'history': t.key('my own draft'); t.key('ctrl-c'); time.sleep(.5); t.key('up'); time.sleep(.4); t.show('ctrl-c, then up'); t.key('ctrl-c'); time.sleep(3); t.key('draft two'); t.key('ctrl-u'); t.key('ctrl-y'); time.sleep(.4); t.show('ctrl-u, then ctrl-y')
    if case == 'help': t.key('?'); time.sleep(1); print('\n'.join(l for l in t.lines() if l))
finally: t.close()
