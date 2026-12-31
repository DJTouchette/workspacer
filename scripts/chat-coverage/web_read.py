#!/usr/bin/env python3
"""Reads one provider's chat on /m-next, /m, /remote and in the Timeline
plugin: while the agent runs, after the engine was killed and started again
(with the pages left open), stopped, and stopped after another restart.
web_read.py <provider>"""
from web_lib import *

provider = sys.argv[1]
rig = WebRig('web-read-' + provider); with_plugin(rig)
out = Results('read-' + provider)


def reads(phase, id, turns, b, listed=True):
    c = lambda what, run: out.check(provider, phase, what, run)
    limes = ['%d-lime' % (40 + n) for n in range(1, turns + 1)]
    n = Next(b, 'next-' + phase.replace('+', ''))
    def from_list():
        n.hash('#/'); 
        if not n.wait('return !!document.querySelector(arg)', 15, '[data-open="%s"]' % id): return False, 'not in the list: ' + n.text()
        n.shot('%s-%s-next-list' % (provider, phase))
        n.click('[data-open="%s"]' % id)
        n.shows('answer-%d-kiwi' % turns, 20, '[data-tx]'); time.sleep(0.4)
        return whole(n.tx(), turns)
    c('next: opened from the list', from_list)
    def tools(): n.expand(); return holds(n.tx(), *limes)
    c('next: tool calls and output', tools)
    n.shot('%s-%s-next-chat' % (provider, phase))
    # Only these are sent any reasoning by the fake model or the stand-in.
    thinks = any('thought-1-plum' in str(i.get('text')) for i in rig.items(id) if i['kind'] == 'reasoning')
    if provider in ('claude', 'codex', 'antigravity'): c('the engine has the reasoning', lambda: thinks)
    if thinks: c('next: reasoning', lambda: (n.tx().count('thought-1-plum') > 1, 'only in the question'))
    def history(q):
        n.hash('#/history'); time.sleep(0.6); n.fill('input[type=search]', q)
        row = n.wait('''const b = document.querySelector('[data-open="' + arg + '"]'); return b && b.closest('.hrow').innerText''', 6, id)
        return row
    def in_history():
        row = history('')
        n.shot('%s-%s-next-history' % (provider, phase))
        if not row: return False, 'no row: ' + n.text()
        return True
    c('next: listed in History', in_history)
    def prompt():
        got = [r for r in rig.bus('sessions.history', {}).get('sessions', []) if r.get('sessionId') == id]
        return bool(got) and 'question-1-mango' in str(got[0].get('firstPrompt')), got
    c('History row holds the first prompt', prompt)
    c('next: History finds the prompt', lambda: (bool(history('question-1-mango')), 'no session row: ' + n.text()[-500:]))
    def open_history():
        history(''); n.click('[data-open="%s"]' % id); n.shows('answer-%d-kiwi' % turns, 20, '[data-tx]'); return whole(n.tx(), turns)
    c('next: opened from History', open_history)
    def hit():
        n.hash('#/history'); time.sleep(0.5); n.fill('input[type=search]', 'answer-1-kiwi')
        if not n.wait('return !!document.querySelector("[data-hit]")', 15): return False, 'no hit: ' + n.text()[-500:]
        n.shot('%s-%s-next-search' % (provider, phase))
        n.click('[data-hit]'); 
        if not n.shows('answer-1-kiwi', 20, '[data-tx]'): return False, n.text()
        time.sleep(0.6); n.shot('%s-%s-next-hit' % (provider, phase)); return whole(n.tx(), turns)
    c('next: opened from a search hit', hit)
    c('next: no page errors', lambda: (not [x for x in n.said() if 'pageerror' in x], n.said()))
    n.close()

    o = Old(b, 'old-' + phase.replace('+', ''))
    def old_list():
        if not o.wait('''return !!document.querySelector('[data-open="' + arg + '"], [data-resume="' + arg + '"]')''', 15, id): return False, 'not listed: ' + o.text()
        o.shot('%s-%s-old-list' % (provider, phase))
        if o.eval('''return !!document.querySelector('[data-open="' + arg + '"]')''', id): o.click('[data-open="%s"]' % id)
        else: return False, 'only offered to resume'
        o.shows('answer-%d-kiwi' % turns, 20); time.sleep(0.3)
        return whole(o.text(), turns)
    c('m: opened from the list', old_list)
    def old_tools():
        o.eval("document.querySelectorAll('main button, .body button').forEach((b) => { if (/tool|step|ran|echo|command/i.test(b.innerText)) b.click(); })"); time.sleep(0.3)
        t = o.text(); return (t.count('echo $((41') + t.count('echo $((40+1') > 1, t[-700:])
    c('m: tool call shown', old_tools)
    o.shot('%s-%s-old-chat' % (provider, phase)); o.close()

    r = Remote(b, 'remote-' + phase.replace('+', ''))
    def remote():
        if not r.wait('return !!document.querySelector(".card")', 15): return False, 'not listed: ' + r.text()
        r.shot('%s-%s-remote-list' % (provider, phase)); r.click('.card .cwd')
        r.shows('answer-%d-kiwi' % turns, 20); time.sleep(0.3)
        return whole(r.text('#msgs'), turns)
    c('remote: opened from the list', remote)
    c('remote: tool call shown', lambda: (bool(r.eval('return document.querySelectorAll("#msgs .tool").length')), r.text('#msgs')))
    r.shot('%s-%s-remote-chat' % (provider, phase)); r.close()

    p = plugin_page(b, name='plugin-' + phase.replace('+', ''), session=id)
    def plugin():
        if not p.wait('''return [...document.querySelectorAll('#picker option')].some((o) => o.value === arg)''', 15, id): return False, 'not in the picker: ' + p.text()
        p.shows('answer-%d-kiwi' % turns, 15, '#chat'); return whole(p.text('#chat'), turns)
    c('timeline: the chat', plugin)
    c('timeline: tool output', lambda: holds(p.eval("document.querySelectorAll('details').forEach((d) => d.open = true); return document.querySelector('#chat').innerText"), *limes))
    if thinks: c('timeline: reasoning', lambda: (bool(p.eval("return document.querySelectorAll('#chat .thinking').length")), 'no thinking row'))
    c('timeline: counts commands', lambda: (('commands %d' % turns) in p.text('#stats').replace('\n', ' '), p.text('#stats')))
    p.shot('%s-%s-timeline' % (provider, phase)); p.close()


def main():
    rig.start(); rig.bus('config.save', {'ui': {'simpleChat': False}})
    b = Browser(rig)
    id = rig.launch(provider, ask(1))
    out.check(provider, 'running', 'agent answers', lambda: (rig.has(id, 'answer-1-kiwi') and rig.settled(id), rig.chat(id)))
    # Sent from the page itself, as a person does.
    n = Next(b, 'open'); n.chat(id); n.send(ask(2)); 
    out.check(provider, 'running', 'next: a message sent there', lambda: (rig.has(id, 'answer-2-kiwi'), n.text()))
    rig.settled(id); reads('running', id, 2, b)
    o = Old(b, 'old-open'); o.chat(id); o.shows('answer-2-kiwi')
    rig.kill(); time.sleep(1); rig.start(); rig.settled(id)
    def still(page, text, turns):
        time.sleep(4); return whole(text(), turns)
    out.check(provider, 'killed+up', 'next left open: nothing doubled', lambda: still(n, n.tx, 2))
    out.check(provider, 'killed+up', 'm left open: nothing doubled', lambda: still(o, o.text, 2))
    n.send(ask(3))
    out.check(provider, 'killed+up', 'next left open: goes on', lambda: (rig.has(id, 'answer-3-kiwi') and n.wait('return document.querySelector("[data-tx]").innerText.split("answer-3-kiwi").length > 2', 20), rig.chat(id)[-3:]))
    out.check(provider, 'killed+up', 'next left open: 3 turns once', lambda: still(n, n.tx, 3))
    out.check(provider, 'killed+up', 'm left open: 3 turns once', lambda: still(o, o.text, 3))
    n.close(); o.close()
    rig.settled(id); reads('killed+up', id, 3, b)
    rig.end(id); time.sleep(1); reads('stopped', id, 3, b)
    rig.kill(); rig.start(); reads('stopped+up', id, 3, b)
    out.save()


if __name__ == '__main__':
    try: main()
    finally: rig.close()
