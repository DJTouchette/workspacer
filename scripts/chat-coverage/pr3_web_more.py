#!/usr/bin/env python3
"""More of /m-next that the web_*.py scripts do not reach. pr3_web_more.py <part> <provider>
  offline    the phone without a network over two turns and an engine restart, and a message written meanwhile
  term       an agent in a terminal: page left open, killed, goes on, stopped, files gone
  carried    a chat continued with the other provider: its earlier part, after a restart, files gone
  old        /m and /remote: running, stopped, after a restart (a quick look)"""
from web_lib import *

what, provider = sys.argv[1], sys.argv[2]
rig = WebRig('more-%s-%s' % (what, provider)); out = Results('more-%s-%s' % (what, provider))
c = lambda phase, name, run: out.check(provider, phase, name, run)


def lose_files():
    for own in ('.claude/projects', '.codex/sessions', '.codex/archived_sessions'): shutil.rmtree(rig.home + '/' + own, ignore_errors=True)


def offline(b):
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id); n = Next(b, 'o'); n.chat(id); n.shows('answer-1-kiwi', 10, '[data-tx]')
    net = lambda off: n.node('await page.context().setOffline(off); await page.evaluate((o) => window.dispatchEvent(new Event(o ? "offline" : "online")), off)', off=off)
    for phase, kill in (('offline', False), ('offline, engine killed', True)):
        k = 2 if not kill else 4
        net(True); time.sleep(1); rig.say(id, ask(k)); rig.has(id, 'answer-%d-kiwi' % k); rig.settled(id)
        if kill: rig.restart(); rig.settled(id)   # the restart closes the socket for sure
        else: time.sleep(20)
        n.shot('%s-%s' % (provider, phase.replace(', ', '-').replace(' ', '-')))
        try: n.fill('[data-input]', 'question-%d-mango\nSAY answer-%d-kiwi' % (k + 1, k + 1)); n.eval("document.querySelector('[data-send]').click()")
        except Exception as e: print('     sending offline:', str(e)[:100])
        time.sleep(1); print('     offline the page says:', (n.text('#notice') + ' | ' + n.text('[data-dock]')).replace('\n', ' / ')[:300]); net(False)
        c(phase, 'back online: what was said meanwhile', lambda: (n.wait('return document.querySelector("[data-tx]").innerText.split(arg).length > 2', 40, 'answer-%d-kiwi' % k), n.tx()[-400:]))
        if not rig.has(id, 'question-%d-mango' % (k + 1), 15, None):
            left = n.eval("return document.querySelector('[data-input]').value"); print('     not sent by itself; in the box: %r' % left[:60])
            c(phase, 'the unsent message is kept', lambda: ('question-%d' % (k + 1) in left + n.text(), n.text()[-400:])); n.fill('[data-input]', 'question-%d-mango\nSAY answer-%d-kiwi' % (k + 1, k + 1)); n.click('[data-send]')
        rig.has(id, 'answer-%d-kiwi' % (k + 1)); rig.settled(id); time.sleep(3); c(phase, 'all turns once, in order', lambda: whole(n.tx(), k + 1))


def term(b):
    id = rig.launch(provider, None if provider == 'codex' else ask(1), transport='pty'); print('     transport', rig.row(id).get('transport'), rig.row(id).get('mode'))
    if provider == 'codex': time.sleep(6); rig.say(id, ask(1))
    c('running', 'agent answers', lambda: (rig.has(id, 'answer-1-kiwi', 60), str(rig.row(id))[:300] + str(rig.chat(id)))); rig.settled(id)
    n = Next(b, 't'); n.chat(id); n.send(ask(2)); rig.has(id, 'answer-2-kiwi'); rig.settled(id); time.sleep(3)
    def look(phase, turns):
        n.expand(); n.shot('%s-term-%s' % (provider, phase.replace(', ', '-')))
        c(phase, 'left open: whole, once', lambda: whole(n.tx(), turns)); c(phase, 'left open: tool output', lambda: holds(n.tx(), '41-lime', '42-lime'))
        m = Next(b, 'tf'); m.chat(id); m.shows('answer-%d-kiwi' % turns, 15, '[data-tx]'); m.expand(); c(phase, 'loaded anew: whole, once', lambda: whole(m.tx(), turns)); c(phase, 'loaded anew: tool output', lambda: holds(m.tx(), '41-lime', '42-lime')); m.close()
    look('running', 2); rig.restart(); rig.settled(id); time.sleep(17); look('killed+up', 2)
    n.send(ask(3)); c('killed+up', 'goes on', lambda: (rig.has(id, 'answer-3-kiwi'), rig.chat(id)[-3:])); rig.settled(id); time.sleep(3); look('goes on', 3)
    rig.end(id); time.sleep(3); look('stopped', 3); rig.kill(); lose_files(); rig.start(); time.sleep(17); look('files gone', 3)


def carried(b):
    other = 'codex' if provider == 'claude' else 'claude'
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id); rig.say(id, ask(2)); rig.has(id, 'answer-2-kiwi'); rig.settled(id)
    new = rig.bus('launch.spawn', {'provider': other, 'cwd': rig.project, 'skipPermissions': True, 'continuesFrom': id, 'message': ask(3)})['sessionId']; rig.has(new, 'answer-3-kiwi'); rig.settled(new); time.sleep(1)
    print('     new agent was told:', [t[:160] for k, t in rig.chat(new) if k == 'user_message'], 'asked', 'answer-1-kiwi' in json.dumps([r['turns'] for r in rig.requests()[-2:]]))
    def look(phase):
        n = Next(b, 'c'); n.chat(new); n.shows('answer-3-kiwi', 15, '[data-tx]'); n.pull_older(30); time.sleep(1.5); n.pull_older(30); n.expand(); t = n.tx(); n.shot('%s-carried-%s' % (provider, phase))
        c(phase, 'the earlier part is above', lambda: holds(t, 'question-1-mango', 'answer-2-kiwi', '41-lime', 'question-3-mango')); n.close()
    look('running'); rig.restart(); rig.settled(new); look('killed+up'); rig.end(new); rig.kill(); lose_files(); rig.start(); look('files gone')


def old(b):
    id = rig.launch(provider, ask(1)); rig.has(id, 'answer-1-kiwi'); rig.settled(id)
    def look(phase):
        o = Old(b, 'o'); o.chat(id); o.shows('answer-1-kiwi', 15); time.sleep(.5); c(phase, '/m', lambda: whole(o.text(), 1)); o.close()
        r = Remote(b, 'r'); r.wait('return !!document.querySelector(".card")', 10); r.click('.card .cwd'); r.shows('answer-1-kiwi', 15); time.sleep(.5); c(phase, '/remote', lambda: whole(r.text('#msgs'), 1)); r.close()
    look('running'); rig.restart(); rig.settled(id); look('killed+up'); rig.end(id); time.sleep(1); look('stopped'); rig.kill(); lose_files(); rig.start(); look('files gone')


if __name__ == '__main__':
    try: rig.start(); rig.bus('config.save', {'ui': {'simpleChat': False}}); globals()[what](Browser(rig)); out.save()
    finally: rig.close()
